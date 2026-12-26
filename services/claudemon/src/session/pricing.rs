//! Per-model pricing: one built-in longest-prefix table for every provider,
//! plus user overrides from `~/.workspacer/model-rates.json`.
//!
//! The built-ins are list prices (USD per million tokens). They WILL drift as
//! vendors reprice — that's what the overrides file is for: any JSON object of
//! `{ "<model-prefix>": { "input": _, "output": _, "cached_input": _,
//! "context_limit": _ } }` participates in the same longest-prefix match and
//! beats a built-in of equal length. The file is re-read when its mtime
//! changes, so edits apply without restarting the daemon.
//!
//! Two consumers:
//!  - `usage.rs` (Claude JSONL costing) reads input/output/context_limit and
//!    keeps its own cache-tier multipliers for the fields Claude itemizes;
//!  - `UsageAcc::status_line` (managed providers) calls [`estimate_cost`] when
//!    an adapter reports cumulative tokens but no native cost figure (Codex —
//!    OpenAI's wire carries no dollars).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use directories::BaseDirs;
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct ModelRates {
    /// USD per million input tokens.
    pub input: f64,
    /// USD per million output tokens.
    pub output: f64,
    /// USD per million cache-read input tokens. Absent → provider default
    /// (Claude bills reads at 0.1× input; OpenAI entries set it explicitly).
    #[serde(default)]
    pub cached_input: Option<f64>,
    /// The user's EXPLICIT window override, and nothing else. No built-in
    /// carries one: the window is the business of
    /// contracts/model-context-windows.json (see [`super::windows`]), and this
    /// field exists only so a person can overrule that table for a model this
    /// build has never heard of. `None` here means "the user said nothing",
    /// which is why [`super::windows::resolve_window`] can rank it above the
    /// `[1m]` marker without a coarse alias ever losing to an absent override.
    #[serde(default)]
    pub context_limit: Option<u64>,
}

const fn rates(input: f64, output: f64, cached_input: Option<f64>) -> ModelRates {
    ModelRates {
        input,
        output,
        cached_input,
        context_limit: None,
    }
}

/// List pricing. Anthropic's rows were read from its own pricing page on
/// 2026-12-24 (platform.claude.com/docs/en/about-claude/pricing). Longest
/// matching prefix wins (see [`builtin_match`]); overrides from
/// `~/.workspacer/model-rates.json` win length ties.
const BUILTIN: &[(&str, ModelRates)] = &[
    // Anthropic. A family row prices the generations without a row of their
    // own: Fable/Mythos 5 $10/$50, Opus 4.5 to 5 $5/$25, Sonnet 4.x $3/$15,
    // Haiku 4.5 $1/$5; Opus 4.1 and older kept $15/$75. Cache reads are 0.1x
    // input unless the row names a rate.
    //
    // NOTE on the legacy Opus keys (kept in lock-step with modelUsage.ts's
    // MODEL_RATES): transcripts carry the *dated* ids. Opus 4.0 is
    // 'claude-opus-4-20250514' — which does NOT start with the 'claude-opus-4-0'
    // alias — so it needs its own 'claude-opus-4-20' prefix (dated 4.0 ids are
    // the only ids that continue "4-2" with a "0"). Opus 4.1 is
    // 'claude-opus-4-1-20250805', so the key carries a trailing '-'
    // ('claude-opus-4-1-') to pin it to the 4.1 generation only — a bare
    // 'claude-opus-4-1' prefix would also swallow 4.10–4.19
    // ('claude-opus-4-10…'), which are current generations and should price at
    // the generic 5/25. Claude 3 Opus ids ('claude-3-opus-20240229') don't
    // start with 'claude-opus' at all, hence the separate 'claude-3-opus' entry.
    // Fable / Mythos carry no window here any more. This table is PRICE only:
    // the window comes from contracts/model-context-windows.json via
    // session::windows, which knows they are 1M-native. A built-in that also
    // held a window was one of the five parallel window tables, and the two it
    // covered (these) disagreed with none of them only by luck.
    ("claude-fable", rates(10.0, 50.0, None)),
    ("claude-fable-5-1", rates(10.0, 50.0, Some(0.25))),
    ("claude-fable-5-2", rates(8.0, 40.0, Some(0.20))),
    ("claude-mythos", rates(10.0, 50.0, None)),
    ("claude-mythos-5-1", rates(10.0, 50.0, Some(0.25))),
    ("claude-mythos-5-2", rates(8.0, 40.0, Some(0.20))),
    ("claude-opus", rates(5.0, 25.0, None)),
    ("claude-opus-5-5", rates(4.0, 20.0, Some(0.20))),
    ("claude-opus-5-6", rates(4.0, 20.0, Some(0.20))),
    ("claude-opus-4-1-", rates(15.0, 75.0, None)),
    ("claude-opus-4-0", rates(15.0, 75.0, None)),
    ("claude-opus-4-20", rates(15.0, 75.0, None)),
    ("claude-3-opus", rates(15.0, 75.0, None)),
    ("claude-sonnet", rates(3.0, 15.0, None)),
    ("claude-sonnet-5", rates(2.0, 10.0, None)),
    ("claude-sonnet-5-5", rates(2.0, 10.0, Some(0.10))),
    ("claude-sonnet-5-6", rates(2.0, 10.0, Some(0.10))),
    ("claude-haiku", rates(1.0, 5.0, None)),
    // Prompts over 100K tokens cost more: see `LONG_PROMPT`.
    (HAIKU_5_5, rates(0.10, 0.50, None)),
    // OpenAI (Codex models). Cached input is billed at its own (much lower)
    // rate; the wire reports cached as a subset of input tokens.
    // The dotted generations (gpt-5.5, gpt-5.6) and gpt-6 are NOT PRICED:
    // their list prices could not be confirmed, and these rows do not stand
    // in for them.
    ("gpt-5", rates(1.25, 10.0, Some(0.125))),
    ("gpt-5-codex", rates(1.25, 10.0, Some(0.125))),
    ("gpt-5-mini", rates(0.25, 2.0, Some(0.025))),
    ("gpt-5-nano", rates(0.05, 0.40, Some(0.005))),
    ("gpt-5-pro", rates(15.0, 120.0, None)),
    ("codex-mini", rates(1.5, 6.0, Some(0.375))),
    ("o3", rates(2.0, 8.0, Some(0.5))),
    ("o4-mini", rates(1.1, 4.4, Some(0.275))),
    // Also reachable through GitHub Copilot CLI, whose catalog is multi-vendor
    // (see providers/copilot.rs). Copilot bills in AI credits, not dollars, so
    // a copilot session's cost is an ESTIMATE of the underlying vendor list
    // price from these rows — not what GitHub charges your credit balance.
    ("gpt-4.1", rates(2.0, 8.0, Some(0.5))),
    // NOT PRICED, deliberately: Copilot also offers Google Gemini and xAI Grok
    // models. Their current list prices are not something this build can state
    // as fact, and `estimate_cost` returning None (a blank cost readout) is the
    // house rule for an unknown model — an invented rate reads as authoritative.
    // A user who wants them costed writes them into
    // ~/.workspacer/model-rates.json, which participates in the same match.
    // See `copilot_catalog_pricing_coverage_is_explicit` below.
];

const HAIKU_5_5: &str = "claude-haiku-5-5";
/// The one model priced by prompt length: a request whose whole prompt (cache
/// reads and writes included) is over this many tokens costs this many times
/// more, in every column.
const LONG_PROMPT: (u64, f64) = (LONG_PROMPT_TOKENS, 5.0);
/// Where a prompt becomes a long one. Usage folds count tokens on either side
/// of it apart, so changing it makes them read every transcript again.
pub const LONG_PROMPT_TOKENS: u64 = 100_000;

/// Whether `prefix` names `model`. Claude ids match in GitHub Copilot's
/// dotted spelling too (`claude-opus-5.6`); a GPT row prices its own
/// generation only, so `gpt-5` says nothing about `gpt-5.6`.
fn names(prefix: &str, model: &str) -> bool {
    if model.starts_with("claude-") && model.contains('.') {
        return model.replace('.', "-").starts_with(prefix);
    }
    model
        .strip_prefix(prefix)
        .is_some_and(|rest| !rest.starts_with('.'))
}

/// The built-in rates for one request of `prompt_tokens`, and the length of
/// the prefix that matched (a user's override wins ties).
pub fn builtin_match(model: &str, prompt_tokens: u64) -> Option<(ModelRates, usize)> {
    let (prefix, mut found) = BUILTIN
        .iter()
        .filter(|(prefix, _)| names(prefix, model))
        .max_by_key(|(prefix, _)| prefix.len())
        .copied()?;
    if prefix == HAIKU_5_5 && prompt_tokens > LONG_PROMPT.0 {
        found.input *= LONG_PROMPT.1;
        found.output *= LONG_PROMPT.1;
    }
    Some((found, prefix.len()))
}

/// The user's editable overrides file.
pub fn overrides_path() -> Option<PathBuf> {
    Some(
        BaseDirs::new()?
            .home_dir()
            .join(".workspacer")
            .join("model-rates.json"),
    )
}

/// mtime-keyed cache of the parsed overrides file and the [`fingerprint`] it
/// gives, so the hot paths (usage events, status-line assembly) cost one stat,
/// not one parse or one format of the whole rate table.
type CachedOverrides = (Option<SystemTime>, HashMap<String, ModelRates>, u64);
static OVERRIDES: Mutex<Option<CachedOverrides>> = Mutex::new(None);

fn with_overrides<T>(read: impl FnOnce(&HashMap<String, ModelRates>, u64) -> T) -> T {
    let Some(path) = overrides_path() else {
        let none = HashMap::new();
        return read(&none, fingerprint_of(&none));
    };
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut guard = OVERRIDES.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((cached_mtime, table, print)) = guard.as_ref() {
        if *cached_mtime == mtime {
            return read(table, *print);
        }
    }
    let table: HashMap<String, ModelRates> = match mtime {
        None => HashMap::new(), // no file (or unreadable) — built-ins only
        Some(_) => std::fs::read_to_string(&path)
            .ok()
            .map(|s| parse_overrides(&path, &s))
            .unwrap_or_default(),
    };
    let print = fingerprint_of(&table);
    let answer = read(&table, print);
    *guard = Some((mtime, table, print));
    answer
}

fn overrides() -> HashMap<String, ModelRates> {
    with_overrides(|table, _| table.clone())
}

/// Parse the overrides file *per entry*, mirroring the desktop reader
/// (`modelUsage.ts`, which does `typeof ov?.input === 'number' && ...` per
/// entry): validate each entry on its own and skip the ones that aren't a
/// well-formed [`ModelRates`] (missing `input`/`output`, or a non-object value
/// such as a top-level `"_comment": "..."`). A single malformed line must not
/// discard every valid override — that silently diverged the daemon's costs
/// from the desktop's for every overridden model, since both consume the same
/// `~/.workspacer/model-rates.json`.
fn parse_overrides(path: &Path, s: &str) -> HashMap<String, ModelRates> {
    let raw: HashMap<String, serde_json::Value> = match serde_json::from_str(s) {
        Ok(m) => m,
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "model-rates.json is not a JSON object; ignoring");
            return HashMap::new();
        }
    };
    let mut table = HashMap::with_capacity(raw.len());
    for (key, value) in raw {
        match parse_one_override(&value) {
            Some(rates) => {
                table.insert(key, rates);
            }
            None => {
                tracing::warn!(path = %path.display(), key = %key, "model-rates.json entry has no numeric input/output; skipping it");
            }
        }
    }
    table
}

/// Reads one override entry the SAME per-field way modelUsage.ts's `ratesFor`
/// does, so the shared ~/.workspacer/model-rates.json prices a turn identically
/// in this daemon and in the desktop. An entry applies iff `input` and `output`
/// are both numbers; `cached_input` is used iff it is a number (else the
/// provider default) and `context_limit` iff it is a non-negative integer (else
/// the matched window is inherited). The earlier `from_value::<ModelRates>`
/// dropped the WHOLE entry when an OPTIONAL field was wrong-typed (a fractional
/// `context_limit`, a string `cached_input`), so the daemon fell back to the
/// built-in rate while the desktop still applied the override — a silent
/// per-turn cost divergence on the same file.
fn parse_one_override(value: &serde_json::Value) -> Option<ModelRates> {
    let obj = value.as_object()?;
    let input = obj.get("input").and_then(serde_json::Value::as_f64)?;
    let output = obj.get("output").and_then(serde_json::Value::as_f64)?;
    Some(ModelRates {
        input,
        output,
        cached_input: obj.get("cached_input").and_then(serde_json::Value::as_f64),
        context_limit: obj.get("context_limit").and_then(serde_json::Value::as_u64),
    })
}

/// Longest-prefix match over built-ins + user overrides (overrides win ties).
/// None when the model is unknown to both — callers decide their own fallback
/// (Claude costing has a default rate; managed cost estimation stays blank
/// rather than invent numbers).
pub fn rates_for(model: &str) -> Option<ModelRates> {
    rates_for_prompt(model, 0)
}

/// [`rates_for`] one request whose whole prompt is `prompt_tokens` long.
pub fn rates_for_prompt(model: &str, prompt_tokens: u64) -> Option<ModelRates> {
    rates_for_in(model, prompt_tokens, &overrides())
}

fn rates_for_in(
    model: &str,
    prompt_tokens: u64,
    user: &HashMap<String, ModelRates>,
) -> Option<ModelRates> {
    let builtin = builtin_match(model, prompt_tokens);
    let mut best = builtin.map(|(rates, _)| rates);
    let mut best_len = builtin.map_or(0, |(_, len)| len);
    for (prefix, r) in user {
        // `>=` so a user entry beats the built-in of the same prefix.
        if model.starts_with(prefix.as_str()) && prefix.len() >= best_len {
            // No inheritance step any more: no built-in carries a window, so an
            // override that omits `context_limit` simply says nothing about the
            // window and session::windows answers from the contract table. The
            // branch this replaces existed to stop a Fable override from
            // dropping the built-in 1M window onto usage.rs's 200k floor — both
            // of which are gone.
            best = Some(*r);
            best_len = prefix.len();
        }
    }
    best
}

/// Identity of every rate that can price a turn: the built-ins and the user's
/// overrides. A child agent's cached cost under one is stale under any other.
pub fn fingerprint() -> u64 {
    with_overrides(|_, print| print)
}

/// The hash of `format!("{BUILTIN:?}{user:?}")`, with the built-in half — a
/// constant — hashed once: FNV-1a runs left to right, so the user half resumes
/// from that state and the value is unchanged.
fn fingerprint_of(user: &HashMap<String, ModelRates>) -> u64 {
    static BUILTIN_STATE: std::sync::LazyLock<u64> =
        std::sync::LazyLock::new(|| super::usage::fnv1a(format!("{BUILTIN:?}").as_bytes()));
    let mut user: Vec<(&String, &ModelRates)> = user.iter().collect();
    user.sort_by(|a, b| a.0.cmp(b.0));
    super::usage::fnv1a_from(*BUILTIN_STATE, format!("{user:?}").as_bytes())
}

/// The user's explicit window override for a model, if they wrote one.
///
/// This is rank 2 of the window hierarchy (see
/// [`super::windows::resolve_window`]) — above the `[1m]` marker, because a
/// person who writes `context_limit` into ~/.workspacer/model-rates.json means
/// it, and below only the window the provider itself reported for the session.
pub fn override_window_for(model: &str) -> Option<u64> {
    rates_for(model).and_then(|r| r.context_limit)
}

/// Cumulative USD estimate from cumulative token totals, for providers whose
/// wire reports tokens but no dollars. `input` INCLUDES `cached_input` (the
/// Codex wire's shape); cache reads bill at the entry's `cached_input` rate,
/// falling back to 0.1× input. None when the model is unknown/absent — an
/// invented rate would be worse than a blank readout.
pub fn estimate_cost(
    model: Option<&str>,
    input: Option<u64>,
    cached_input: Option<u64>,
    output: Option<u64>,
) -> Option<f64> {
    let r = rates_for(model?)?;
    let input = input.unwrap_or(0);
    let cached = cached_input.unwrap_or(0).min(input);
    let fresh = (input - cached) as f64;
    let cached_rate = r.cached_input.unwrap_or(r.input * 0.1);
    let dollars =
        fresh * r.input + cached as f64 * cached_rate + output.unwrap_or(0) as f64 * r.output;
    Some(dollars / 1_000_000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_hashes_the_builtins_once_without_changing_its_value() {
        // The cached built-in half must reproduce the whole-string hash.
        let mut user = HashMap::new();
        user.insert("gpt-9".to_string(), rates(1.0, 2.0, Some(0.1)));
        user.insert("claude-x".to_string(), rates(3.0, 4.0, None));
        for table in [HashMap::new(), user] {
            let mut sorted: Vec<(String, ModelRates)> = table.clone().into_iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                fingerprint_of(&table),
                crate::session::usage::fnv1a(format!("{BUILTIN:?}{sorted:?}").as_bytes())
            );
        }
    }

    #[test]
    fn longest_prefix_wins() {
        assert_eq!(
            rates_for_in("gpt-5-codex-preview", 0, &HashMap::new())
                .unwrap()
                .input,
            1.25
        );
        // gpt-5-mini must not fall back to the shorter gpt-5 entry.
        assert_eq!(
            rates_for_in("gpt-5-mini-2027", 0, &HashMap::new())
                .unwrap()
                .input,
            0.25
        );
        assert!(rates_for_in("gemini-3", 0, &HashMap::new()).is_none());
    }

    #[test]
    fn user_override_without_context_limit_says_nothing_about_the_window() {
        // Was: "inherits the built-in window". No built-in has one now — this
        // table prices, contracts/model-context-windows.json sizes — so an
        // override that only tweaks input/output must leave `context_limit`
        // absent, and the window comes from the contract instead. Fable stays
        // 1M either way, which is the outcome the old inheritance branch was
        // protecting; it just no longer travels through the pricing table.
        let mut user = HashMap::new();
        user.insert("claude-fable".to_string(), rates(8.0, 40.0, None));
        let r = rates_for_in("claude-fable-5", 0, &user).unwrap();
        assert_eq!(r.input, 8.0);
        assert_eq!(r.output, 40.0);
        assert_eq!(
            r.context_limit, None,
            "the user said nothing about a window"
        );
        assert_eq!(
            crate::session::windows::window_for("claude-fable-5"),
            Some(1_000_000),
            "and the contract table still knows Fable is 1M-native"
        );
    }

    #[test]
    fn no_builtin_carries_a_window() {
        // Closure on the five-tables problem from the pricing side: if a window
        // ever creeps back into BUILTIN it becomes a second opinion that
        // outranks the contract table for that model, silently, for whichever
        // engine happens to read it.
        for (prefix, r) in BUILTIN {
            assert_eq!(
                r.context_limit, None,
                "built-in {prefix:?} carries a context_limit; windows live in                  contracts/model-context-windows.json, not here"
            );
        }
    }

    #[test]
    fn malformed_entry_does_not_discard_valid_overrides() {
        // Regression (idx 20/25): the shared ~/.workspacer/model-rates.json is
        // read by BOTH the TS engine (modelUsage.ts) and this Rust engine. TS
        // validates per-entry (skips only `broken`), so a valid `gpt-5-codex`
        // override still applies. Rust must not do all-or-nothing whole-file
        // parsing, or the same file yields different rates across the two
        // processes. Also covers a top-level non-object value (`_comment`).
        let json = r#"{"_comment":"my rates","gpt-5-codex":{"input":9,"output":90},"broken":{"output":5}}"#;
        let table = parse_overrides(std::path::Path::new("model-rates.json"), json);

        // The malformed / non-rate entries are skipped, not the whole file.
        assert!(
            !table.contains_key("broken"),
            "malformed entry must be dropped"
        );
        assert!(
            !table.contains_key("_comment"),
            "non-object entry must be dropped"
        );

        // The good entry survives with its override rates.
        let r = table
            .get("gpt-5-codex")
            .expect("valid gpt-5-codex override must be kept");
        assert_eq!(r.input, 9.0);
        assert_eq!(r.output, 90.0);

        // End-to-end: the override actually beats the built-in 1.25/10.
        let priced = rates_for_in("gpt-5-codex", 0, &table).expect("gpt-5-codex must resolve");
        assert_eq!(priced.input, 9.0, "override must win over built-in");
        assert_eq!(priced.output, 90.0);
    }

    #[test]
    fn wrongtyped_optional_field_still_applies_the_override() {
        // The shared model-rates.json is read by BOTH engines. modelUsage.ts
        // validates PER FIELD: an entry with numeric input+output applies even
        // when an OPTIONAL field (cached_input, context_limit) is wrong-typed —
        // the bad optional is just treated as absent. Rust used to deserialize
        // the whole entry with `from_value::<ModelRates>`, so a fractional
        // context_limit or a string cached_input dropped the ENTIRE entry and
        // the daemon fell back to the built-in $3 sonnet rate while the desktop
        // applied the override's $5. Same file, 40% cost divergence.
        for json in [
            r#"{"claude-sonnet":{"input":5,"output":25,"context_limit":1000000.5}}"#,
            r#"{"claude-sonnet":{"input":5,"output":25,"cached_input":"oops"}}"#,
            r#"{"claude-sonnet":{"input":5,"output":25,"context_limit":-1}}"#,
        ] {
            let table = parse_overrides(std::path::Path::new("model-rates.json"), json);
            let r = rates_for_in("claude-sonnet-4-6", 0, &table).expect("sonnet must resolve");
            assert_eq!(
                r.input, 5.0,
                "override input must apply despite the wrong-typed optional field ({json})"
            );
            assert_eq!(r.output, 25.0);
            // The wrong-typed optional field is treated as absent, so the window
            // is inherited from the matched built-in (sonnet carries None here,
            // which usage.rs floors like the desktop's default) — never the
            // fractional/negative value, which the desktop now also rejects.
            assert_eq!(
                r.context_limit, None,
                "bad window discarded, inherited from builtin ({json})"
            );
        }
    }

    #[test]
    fn user_override_beats_builtin_of_same_prefix() {
        let mut user = HashMap::new();
        user.insert("gpt-5-codex".to_string(), rates(9.0, 90.0, Some(0.9)));
        let r = rates_for_in("gpt-5-codex", 0, &user).unwrap();
        assert_eq!(r.input, 9.0);
        // Unrelated models still hit the built-ins.
        assert_eq!(rates_for_in("gpt-5", 0, &user).unwrap().input, 1.25);
    }

    #[test]
    fn legacy_opus_ids_price_at_15_75_current_at_5_25() {
        // Regression guards for the drift the shared fixture caught:
        // dated Opus 4.0 and Claude 3 Opus must price at legacy 15/75, while
        // current dated Opus 4.x (incl. 4.10+) stay on the generic 5/25.
        let cases: &[(&str, f64, f64)] = &[
            // Legacy 15/75.
            ("claude-opus-4-1-20250805", 15.0, 75.0),
            ("claude-opus-4-20250514", 15.0, 75.0), // dated Opus 4.0
            ("claude-3-opus-20240229", 15.0, 75.0),
            // Current 5/25 — the trailing-dash pin must NOT swallow 4.10.
            ("claude-opus-4-10-20260601", 5.0, 25.0),
            ("claude-opus-4-8-20260101", 5.0, 25.0),
        ];
        for (model, input, output) in cases {
            let r = rates_for_in(model, 0, &HashMap::new())
                .unwrap_or_else(|| panic!("{model} must have a built-in rate"));
            assert_eq!(r.input, *input, "input rate for {model}");
            assert_eq!(r.output, *output, "output rate for {model}");
        }
    }

    /// Cross-language pricing contract: every id in the shared fixture
    /// (`contracts/model-pricing-cases.json`, also consumed by a TS test) must
    /// price identically here. This is the drift guard between `BUILTIN` and
    /// modelUsage.ts's `MODEL_RATES`. Loaded via `include_str!` so it's
    /// compile-time and CWD-independent.
    #[test]
    fn matches_shared_pricing_contract() {
        #[derive(serde::Deserialize)]
        struct Case {
            model: String,
            input: f64,
            output: f64,
            #[allow(dead_code)]
            note: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Contract {
            cases: Vec<Case>,
        }

        const FIXTURE: &str = include_str!("../../../../contracts/model-pricing-cases.json");
        let contract: Contract =
            serde_json::from_str(FIXTURE).expect("model-pricing-cases.json parses");
        assert!(!contract.cases.is_empty(), "fixture has cases");
        for case in &contract.cases {
            let r = rates_for_in(&case.model, 0, &HashMap::new())
                .unwrap_or_else(|| panic!("no built-in rate for contract model {}", case.model));
            assert_eq!(r.input, case.input, "input rate for {}", case.model);
            assert_eq!(r.output, case.output, "output rate for {}", case.model);
        }
    }

    #[test]
    fn the_long_prompt_price_applies_past_its_threshold_only() {
        let none = HashMap::new();
        let rate = |tokens| {
            let r = rates_for_in("claude-haiku-5-5", tokens, &none).unwrap();
            (r.input, r.output)
        };
        assert_eq!(rate(100_000), (0.10, 0.50));
        assert_eq!(rate(100_001), (0.50, 2.50));
        // Copilot's spelling, and a model with one price at any length.
        let dotted = rates_for_in("claude-opus-5.6", 900_000, &none).unwrap();
        assert_eq!((dotted.input, dotted.cached_input), (4.0, Some(0.20)));
        // What a user wrote is what they get, at any length.
        let user = HashMap::from([("claude-haiku-5-5".to_owned(), rates(7.0, 8.0, None))]);
        let own = rates_for_in("claude-haiku-5-5", 900_000, &user).unwrap();
        assert_eq!(own.input, 7.0);
    }

    /// The Copilot catalog spans four vendors, and this build prices two of
    /// them. That split is a decision, not an oversight, so it is pinned: a
    /// blank cost for a Gemini/Grok session is the intended behaviour (an
    /// invented rate would read as authoritative), and if someone later adds
    /// real figures this test is where they say so.
    #[test]
    fn copilot_catalog_pricing_coverage_is_explicit() {
        // Priced: the Anthropic and OpenAI families Copilot exposes, in
        // Copilot's own dotted id spelling (`claude-sonnet-4.6`, not
        // `claude-sonnet-4-6`) — the prefix match must survive that.
        for model in [
            "claude-opus-4.6",
            "claude-sonnet-4.6",
            "claude-haiku-4.5",
            "gpt-5-mini",
            "gpt-4.1",
        ] {
            assert!(
                rates_for_in(model, 0, &HashMap::new()).is_some(),
                "{model} is reachable through copilot and must have a rate"
            );
        }
        // Not priced, on purpose — blank beats invented.
        for model in [
            "gemini-3-pro",
            "gemini-3.5-flash",
            "grok-4.6",
            "gpt-5.3-codex",
            "gpt-5.6-sol",
            "gpt-6-sol",
        ] {
            assert!(
                rates_for_in(model, 0, &HashMap::new()).is_none(),
                "{model} has no defensible list price in this build; if you are \
                 adding one, update modelUsage.ts and contracts/model-pricing-cases.json \
                 in the same commit"
            );
        }
    }

    #[test]
    fn estimate_prices_cached_tokens_at_the_cached_rate() {
        // 1M fresh + 1M cached + 1M output on gpt-5-codex:
        // 1.25 + 0.125 + 10.0 = 11.375
        let c = estimate_cost(
            Some("gpt-5-codex"),
            Some(2_000_000),
            Some(1_000_000),
            Some(1_000_000),
        )
        .unwrap();
        assert!((c - 11.375).abs() < 1e-9);
        // Unknown model → None, not a made-up figure.
        assert!(estimate_cost(Some("mystery-lm"), Some(1000), None, Some(10)).is_none());
        assert!(estimate_cost(None, Some(1000), None, Some(10)).is_none());
    }
}
