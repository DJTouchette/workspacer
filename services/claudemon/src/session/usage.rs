//! Per-session token/cost/context tracking, ported verbatim from the wks-tui
//! crate's `usage.rs` (which itself mirrors the Electron app's `modelUsage.ts`
//! + `claudeSessionStore.applyUsage`).
//!
//! Every assistant message in Claude Code's JSONL transcript carries a `usage`
//! block and a `model` id. We fold each assistant turn to produce cumulative
//! cost and a point-in-time view of context fullness.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, TryLockError};

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::transcript::Transcript;

/// How a session's cumulative prompt tokens divided between fresh input, cache
/// writes and cache reads.
///
/// Only ever present once a provider has actually reported cache fields.
/// Absence means "not reported", never "zero". Clients must omit the readout
/// rather than draw a session that cached nothing.
///
/// The field names are identical on the wire, so the hub's camelCase
/// projection passes the object through unchanged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheSplit {
    /// Prompt tokens processed fresh, at the full input rate.
    pub fresh: u64,
    /// Prompt tokens written into the cache this session.
    pub write: u64,
    /// Prompt tokens served back from the cache.
    pub read: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub model: Option<String>,
    /// Latest turn's input side — a point-in-time view of context fullness.
    pub context_tokens: u64,
    /// The session's context window, in tokens, or `None` when we DO NOT KNOW.
    ///
    /// Unknown is a real answer here and it is spelled by omitting the key on
    /// the wire — never by a guessed `200_000`, which is how four sites used to
    /// spell it, including the empty usage a pane renders before a single token
    /// has been counted. Same rule as `cache` below: absence means "not
    /// reported", never "zero". Every readout in the repo already hides its
    /// meter on an absent window; this is what finally lets them.
    ///
    /// Resolved by [`super::windows::resolve_window`], never by this module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    /// Cumulative cost over the session. Turns on a model with no known price
    /// are guessed at [`DEFAULT_RATES`]; see `priced_cost_usd`.
    pub cost_usd: f64,
    /// Tokens of turns on models with no known price. Absent when there are
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpriced_tokens: Option<u64>,
    /// `cost_usd` without the guess, for a client that shows
    /// `unpriced_tokens` beside it. Present exactly when that is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priced_cost_usd: Option<f64>,
    /// Cumulative fresh / cache-write / cache-read split of the prompt side.
    /// `None` until a turn arrives carrying cache fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheSplit>,
    /// High-water context occupancy across the fold, for the DRIFT ALARM only.
    /// Never on the wire (`serde(skip)`): it is an input to resolving the
    /// window, not a fact about the session anyone downstream reads.
    #[serde(skip)]
    pub peak_context: u64,
    /// The last main-thread API request the fold saw, for prompt-cache warmth
    /// (see [`super::prompt_cache`]). Never on the wire as part of `usage`:
    /// the derived `prompt_cache` object is what clients read.
    #[serde(skip)]
    pub last_request: Option<super::prompt_cache::RequestObservation>,
}

impl Usage {
    fn spent_before(&mut self, earlier: &Usage) {
        let priced = |usage: &Usage| usage.priced_cost_usd.unwrap_or(usage.cost_usd);
        let priced = priced(self) + priced(earlier);
        self.cost_usd += earlier.cost_usd;
        if let Some(tokens) = earlier.unpriced_tokens {
            *self.unpriced_tokens.get_or_insert_default() += tokens;
        }
        self.priced_cost_usd = self.unpriced_tokens.map(|_| priced);
        if let Some(earlier) = &earlier.cache {
            let cache = self.cache.get_or_insert_default();
            cache.fresh += earlier.fresh;
            cache.write += earlier.write;
            cache.read += earlier.read;
        }
    }
}

struct Rates {
    /// USD per million input tokens. Cache writes bill at a multiple of this
    /// (see `CACHE_WRITE_5M_MULTIPLIER` / `CACHE_WRITE_1H_MULTIPLIER`);
    /// cache-read = the table's cached rate (0.1× input when the entry has
    /// none).
    input: f64,
    output: f64,
    cached_input: Option<f64>,
}

/// Sonnet-tier PRICE defaults for a model the table has never heard of.
///
/// It used to carry `context_limit: 200_000` as well, which is the first of the
/// four places "we do not know" was spelled as a number. An unknown model now
/// has an unknown WINDOW (see [`super::windows::window_for`]); guessing its
/// PRICE is a different call, and a defensible one, because a blank cost reads
/// as free rather than as unknown.
const DEFAULT_RATES: Rates = Rates {
    input: 3.0,
    output: 15.0,
    cached_input: None,
};

/// Longest-prefix match on the transcript `model` id, via the shared pricing
/// table (built-ins + the user's ~/.workspacer/model-rates.json overrides).
/// Unknown models fall back to Sonnet-tier defaults, as before.
fn rates_for(model: Option<&str>, prompt_tokens: u64) -> Rates {
    let Some(model) = model else {
        return DEFAULT_RATES;
    };
    match super::pricing::rates_for_prompt(model, prompt_tokens) {
        Some(r) => Rates {
            input: r.input,
            output: r.output,
            cached_input: r.cached_input,
        },
        None => DEFAULT_RATES,
    }
}

/// Tokens occupying the window this turn: input + both cache tiers.
fn context_tokens_of(usage: &Value) -> u64 {
    usage_u64(usage, "input_tokens")
        + usage_u64(usage, "cache_creation_input_tokens")
        + usage_u64(usage, "cache_read_input_tokens")
}

/// Window implied by the TRANSCRIPT ALONE — the contract table for the model
/// id, plus the user's own override, and nothing else. The session's real
/// signals (a provider-reported window, the `[1m]` marker on the model it was
/// spawned with) do not live in the transcript, so [`Usage::resolve_window`]
/// re-resolves with them the moment a live session is being described.
///
/// `None` is the honest answer for a model no row covers. It used to be
/// `200_000`, and it used to carry a retrospective 200k→1M promotion whose only
/// evidence was the session having exceeded 200k. That promotion is now the
/// DRIFT ALARM inside [`super::windows::resolve_window`]: the same observation,
/// but it disarms a window it disproves instead of inventing a replacement.
fn context_limit_for(model: Option<&str>, observed: u64) -> Option<u64> {
    super::windows::resolve_window(
        model,
        None,
        None,
        model.and_then(super::pricing::override_window_for),
        observed,
    )
}

impl Usage {
    /// Re-resolve `context_limit` from everything the SESSION knows, which is
    /// strictly more than the transcript does: Claude Code strips the `[1m]`
    /// marker from the `model` id it records, so a 1M session and a 200k
    /// session write the same id.
    ///
    /// `reported` is the provider's own window (the status line's
    /// `context_window_size`: Claude's statusLine payload on the PTY path, the
    /// stream `result` frame's `modelUsage.*.contextWindow` on the managed one,
    /// `model_context_window` for Codex). `requested` is the model string the
    /// session was spawned with (`opus[1m]`), which still carries the marker and
    /// is known from token zero.
    ///
    /// The ranking lives in ONE place — [`super::windows::resolve_window`] — so
    /// this method is a call site, not a second opinion. Two things changed from
    /// what shipped before: a user `context_limit` override now outranks the
    /// requested-model marker (it was a `max()`, under which a coarse alias
    /// could silently overrule what the user wrote), and the answer may be
    /// `None`, which is what "we do not know" has to look like.
    pub fn resolve_window(&mut self, reported: Option<u64>, requested: Option<&str>) {
        self.context_limit = super::windows::resolve_window(
            self.model.as_deref(),
            requested,
            reported,
            self.model
                .as_deref()
                .and_then(super::pricing::override_window_for),
            self.peak_context,
        );
    }
}

/// [`usage_for_path`] for a live session, with its window resolved from the
/// session's own signals (see [`Usage::resolve_window`]). This is what every
/// snapshot should use — `usage_for_path` alone can only guess the window.
pub fn usage_for_session(state: &super::state::SessionState) -> Usage {
    describe(fold_session(state, None).unwrap_or_default(), state)
}

/// [`usage_for_session`], unless answering means reading more than `budget`
/// bytes of transcript (or waiting for someone who is reading it): then
/// `None`. What it does read is taken off `budget`, so one budget bounds a
/// whole list of sessions.
pub fn usage_for_session_within(
    state: &super::state::SessionState,
    budget: &mut u64,
) -> Option<Usage> {
    Some(describe(fold_session(state, Some(budget))?, state))
}

/// The usage in `state`'s transcript, with what was spent in those before it.
fn fold_session(state: &super::state::SessionState, mut budget: Option<&mut u64>) -> Option<Usage> {
    let mut usage = match state.transcript_path.as_deref() {
        Some(path) => fold_path(path, budget.as_deref_mut())?,
        None => Usage::default(),
    };
    for path in &state.earlier_transcripts {
        usage.spent_before(&fold_path(path, budget.as_deref_mut())?);
    }
    Some(usage)
}

/// `u`, folded from `state`'s transcript, with what only the session knows.
fn describe(mut u: Usage, state: &super::state::SessionState) -> Usage {
    u.context_limit = super::windows::resolve_window_for_selection_with_requested_spelling(
        u.model.as_deref(),
        state.requested_selection.as_ref(),
        state.requested_model.as_deref(),
        state
            .status_line
            .as_ref()
            .and_then(|sl| sl.context_window_size),
        u.model
            .as_deref()
            .and_then(super::pricing::override_window_for),
        u.peak_context,
    );
    // Claude's own total also covers calls its transcript never shows
    // (background Haiku calls, compaction). It restarts at zero when the
    // process is killed, so it only ever raises the folded figure. It cannot
    // say what it charged a model without a known price, so it never stands
    // for the priced part of a session that used one.
    if let Some(own) = state.status_line.as_ref().and_then(|sl| sl.cost_usd) {
        u.cost_usd = u.cost_usd.max(own);
    }
    u
}

// ── Cache multipliers ────────────────────────────────────────────────
//
// A cache write costs more than fresh input because the write is kept alive for
// a chosen lifetime, and the price scales with that lifetime: 1.25× the base
// input rate at the 5-minute TTL, 2× at the 1-hour TTL. Reads cost 0.1×.
//
// These were a single hardcoded 1.25× until 2026-08-24, which is the 5-minute
// rate. Workspacer's own sessions are almost entirely 1-hour, so every displayed
// cost charged 1.25× for writes the account was billed 2× for: the real write
// cost is 1.6× what was shown. The transcript has carried the answer the whole
// time, in `usage.cache_creation`, which tags each write with its TTL.
//
// Pinned by contracts/model-pricing-cases.json's `cacheMultiplierCases` block.

/// Cache writes held for 5 minutes bill at 1.25× the base input rate.
pub const CACHE_WRITE_5M_MULTIPLIER: f64 = 1.25;
/// Cache writes held for 1 hour bill at 2× the base input rate.
pub const CACHE_WRITE_1H_MULTIPLIER: f64 = 2.0;
/// Cache reads bill at 0.1× the base input rate, absent a per-model rate.
pub const CACHE_READ_MULTIPLIER: f64 = 0.1;

/// Read a `usage` field as a `u64`, warning (and yielding 0) on a value that is
/// present but not a number.
fn usage_u64(usage: &Value, key: &str) -> u64 {
    match usage.get(key) {
        None => 0,
        Some(val) => match val.as_u64() {
            Some(n) => n,
            None => {
                tracing::warn!(field = key, raw = %val, "usage field present but not a valid u64; treating as 0");
                0
            }
        },
    }
}

/// The per-TTL cache-write tokens a turn reports, or `None` when it carries no
/// `cache_creation` block for them to come from.
pub(super) fn cache_write_ttl_split(usage: &Value) -> Option<(u64, u64)> {
    let cc = usage.get("cache_creation")?;
    let m5 = cc.get("ephemeral_5m_input_tokens");
    let m1h = cc.get("ephemeral_1h_input_tokens");
    if m5.is_none() && m1h.is_none() {
        return None;
    }
    Some((
        m5.and_then(Value::as_u64).unwrap_or(0),
        m1h.and_then(Value::as_u64).unwrap_or(0),
    ))
}

/// The fresh / cache-write / cache-read split of one turn's prompt, or `None`
/// when the turn reports no cache fields at all.
///
/// `None` is the honest answer for a turn that says nothing about caching:
/// folding it in as three zeros would make a provider that does not itemize look
/// like one that cached nothing, and every surface downstream would draw a 0%
/// hit rate it has no basis for.
fn cache_split_of(usage: &Value) -> Option<CacheSplit> {
    let has_write = usage.get("cache_creation_input_tokens").is_some();
    let has_read = usage.get("cache_read_input_tokens").is_some();
    if !has_write && !has_read && usage.get("cache_creation").is_none() {
        return None;
    }
    Some(CacheSplit {
        fresh: usage_u64(usage, "input_tokens"),
        write: usage_u64(usage, "cache_creation_input_tokens"),
        read: usage_u64(usage, "cache_read_input_tokens"),
    })
}

/// Billable tokens that share one set of rates.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct BilledTokens {
    /// `None` for turns that never named a model (priced at the defaults).
    model: Option<String>,
    /// The turns' prompts were over [`super::pricing::LONG_PROMPT_TOKENS`],
    /// which some models charge more for.
    long_prompt: bool,
    input: u64,
    cache_write_5m: u64,
    /// Every write not reported as a 5-minute one.
    ///
    /// THE NO-SPLIT FALLBACK, stated rather than assumed: when a turn reports
    /// writes but no `cache_creation` block, we cannot tell which lifetime was
    /// bought, and the whole amount counts as 1-hour. Defaulting to the
    /// cheaper 5m rate reads as a lower bill than the account will see, and a
    /// cost readout that is too low is worse than one that is too high. The
    /// same rule covers writes the split does not account for
    /// (`cache_creation_input_tokens` larger than the two TTL fields sum to).
    cache_write_1h: u64,
    cache_read: u64,
    output: u64,
}

impl BilledTokens {
    fn has_price(&self) -> bool {
        self.model
            .as_deref()
            .is_some_and(|model| super::pricing::rates_for(model).is_some())
    }

    fn tokens(&self) -> u64 {
        self.input
            .saturating_add(self.cache_write_5m)
            .saturating_add(self.cache_write_1h)
            .saturating_add(self.cache_read)
            .saturating_add(self.output)
    }

    /// USD at today's rates. Cache writes bill per TTL, reads 0.1× input
    /// unless the model has its own rate.
    fn cost_usd(&self) -> f64 {
        let prompt = if self.long_prompt {
            super::pricing::LONG_PROMPT_TOKENS + 1
        } else {
            0
        };
        let r = rates_for(self.model.as_deref(), prompt);
        let dollars = self.input as f64 * r.input
            + self.cache_write_5m as f64 * r.input * CACHE_WRITE_5M_MULTIPLIER
            + self.cache_write_1h as f64 * r.input * CACHE_WRITE_1H_MULTIPLIER
            + self.cache_read as f64 * r.cached_input.unwrap_or(r.input * CACHE_READ_MULTIPLIER)
            + self.output as f64 * r.output;
        dollars / 1_000_000.0
    }
}

/// What a session has been billed for, in tokens. Prices are applied when the
/// cost is read, so a new price never means reading a transcript again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Ledger(Vec<BilledTokens>);

impl Ledger {
    fn add(&mut self, model: Option<&str>, usage: &Value) {
        let long_prompt = context_tokens_of(usage) > super::pricing::LONG_PROMPT_TOKENS;
        let at = self
            .0
            .iter()
            .position(|b| b.model.as_deref() == model && b.long_prompt == long_prompt)
            .unwrap_or_else(|| {
                self.0.push(BilledTokens {
                    model: model.map(str::to_owned),
                    long_prompt,
                    ..Default::default()
                });
                self.0.len() - 1
            });
        let billed = &mut self.0[at];
        let written = usage_u64(usage, "cache_creation_input_tokens");
        let (m5, m1h) = cache_write_ttl_split(usage).unwrap_or((0, 0));
        let unattributed = written.saturating_sub(m5.saturating_add(m1h));
        for (total, tokens) in [
            (&mut billed.input, usage_u64(usage, "input_tokens")),
            (&mut billed.cache_write_5m, m5),
            (&mut billed.cache_write_1h, m1h.saturating_add(unattributed)),
            (
                &mut billed.cache_read,
                usage_u64(usage, "cache_read_input_tokens"),
            ),
            (&mut billed.output, usage_u64(usage, "output_tokens")),
        ] {
            *total = total.saturating_add(tokens);
        }
    }

    fn cost_usd(&self) -> f64 {
        self.0.iter().map(BilledTokens::cost_usd).sum()
    }

    /// Put what this adds up to in `usage`.
    fn price(&self, usage: &mut Usage) {
        usage.cost_usd = self.cost_usd();
        let (priced, unpriced): (Vec<_>, Vec<_>) = self.0.iter().partition(|b| b.has_price());
        let tokens = unpriced.iter().map(|b| b.tokens()).sum::<u64>();
        usage.unpriced_tokens = (tokens > 0).then_some(tokens);
        usage.priced_cost_usd =
            (tokens > 0).then(|| priced.iter().map(|b| b.cost_usd()).sum::<f64>());
    }
}

/// USD cost of one turn, through the same ledger a session's cost is read from.
#[cfg(test)]
fn turn_cost_usd(model: Option<&str>, usage: &Value) -> f64 {
    let mut ledger = Ledger::default();
    ledger.add(model, usage);
    ledger.cost_usd()
}

/// USD to send `tokens` of prompt again: `cold` with the cache expired (the
/// whole prefix re-written at the cache-write rate for `ttl_seconds`), `warm`
/// with it still alive (read at the cache-read rate). Same rates and
/// multipliers as [`BilledTokens::cost_usd`], so a cold-resume estimate can never
/// disagree with the cost the turn is later billed at.
pub fn claude_resend_costs(model: Option<&str>, tokens: u64, ttl_seconds: u64) -> (f64, f64) {
    let r = rates_for(model, tokens);
    let write = if ttl_seconds >= 3600 {
        CACHE_WRITE_1H_MULTIPLIER
    } else {
        CACHE_WRITE_5M_MULTIPLIER
    };
    let read = r.cached_input.unwrap_or(r.input * CACHE_READ_MULTIPLIER);
    let tokens = tokens as f64 / 1_000_000.0;
    (tokens * r.input * write, tokens * read)
}

/// Fold a session's transcript (a raw JSON value shaped like
/// `{"messages": [{"role": "...", "raw": <jsonl-row>}]}`) into a [`Usage`].
///
/// This overload accepts the same `Value` shape the wks-tui crate produces,
/// and is kept for parity / testing.
#[cfg(test)]
fn from_transcript_value(tx: &Value) -> Option<Usage> {
    let messages = tx.get("messages")?.as_array()?;
    let mut usage = Usage::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut any = false;
    let mut peak_context: u64 = 0;

    for m in messages {
        if m.get("role").and_then(|r| r.as_str()) != Some("assistant") {
            continue;
        }
        let Some(raw) = m.get("raw") else { continue };
        let Some(msg) = raw.get("message") else {
            continue;
        };
        let Some(u) = msg.get("usage") else { continue };
        any = true;

        let sidechain = raw
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // Neutralize Claude's `<synthetic>` placeholder (see from_transcript).
        let raw_model = msg.get("model").and_then(|m| m.as_str());
        let placeholder = raw_model.is_some_and(|m| m.starts_with('<'));
        let row_model = raw_model.filter(|_| !placeholder);

        // Point-in-time context/model: main thread only, and never from a
        // placeholder row (see from_transcript).
        if !sidechain && !placeholder {
            usage.context_tokens = context_tokens_of(u);
            if let Some(model) = row_model {
                usage.model = Some(model.to_string());
            }
            peak_context = peak_context.max(usage.context_tokens);
            usage.peak_context = peak_context;
            usage.context_limit = context_limit_for(usage.model.as_deref(), peak_context);
        }

        // Cumulative cost — once per distinct message id.
        let id = msg.get("id").and_then(|i| i.as_str()).unwrap_or("");
        if !id.is_empty() && !seen.insert(id.to_string()) {
            continue;
        }
        usage.cost_usd += turn_cost_usd(row_model.or(usage.model.as_deref()), u);
        if let Some(split) = cache_split_of(u) {
            let c = usage.cache.get_or_insert_with(CacheSplit::default);
            c.fresh += split.fresh;
            c.write += split.write;
            c.read += split.read;
        }
    }

    any.then_some(usage)
}

/// Fold a claudemon [`Transcript`] into a [`Usage`]. Context/model come from
/// the last *main-thread* assistant turn; cost accumulates across main and
/// sub-agent (isSidechain) turns alike — each priced at its own model's rates —
/// deduped by message id so streamed blocks of one message aren't
/// double-counted. Returns `None` if no assistant usage was found (empty
/// transcript, no usage blocks, etc.).
///
/// Each `TranscriptMessage.raw` is the whole JSONL row:
/// `{"type": "assistant", "message": {"id": "...", "model": "...", "usage": {...}}}`.
pub fn from_transcript(tx: &Transcript) -> Option<Usage> {
    let mut usage = Usage::default();
    let mut seen: HashSet<String> = HashSet::new();
    // 1M mode is a session-level property: once any main-thread turn exceeds the
    // 200k window the limit must stay promoted even when a later turn's context
    // is smaller (e.g. after auto-compaction). Track the high-water mark, matching
    // the TS reference's `session.peakContext`.
    let mut peak_context: u64 = 0;
    let mut billed = Ledger::default();
    let any = fold_transcript(
        tx,
        &mut usage,
        &mut billed,
        &mut seen,
        &mut peak_context,
        false,
    );
    billed.price(&mut usage);
    any.then_some(usage)
}

/// [`from_transcript`], resumable: fold a transcript in batches and read the
/// same answer as one call over the concatenation, for callers that see a
/// growing file one appended chunk at a time.
#[derive(Debug, Clone, Default)]
pub(super) struct TranscriptFold {
    usage: Usage,
    billed: Ledger,
    seen: HashSet<String>,
    peak_context: u64,
    any: bool,
}

impl TranscriptFold {
    pub(super) fn push(&mut self, tx: &Transcript) {
        self.any |= fold_transcript(
            tx,
            &mut self.usage,
            &mut self.billed,
            &mut self.seen,
            &mut self.peak_context,
            false,
        );
    }

    /// USD at today's rates, once a turn has reported any usage.
    pub(super) fn cost_usd(&self) -> Option<f64> {
        self.any.then(|| self.billed.cost_usd())
    }
}

/// Fold one transcript's assistant turns into `usage`, and what they bill into
/// `billed` (`usage.cost_usd` is the caller's to set), deduping cost by message
/// id via the caller-owned `seen` set and tracking the caller-owned
/// `peak_context` high-water mark. Returns whether any assistant usage block was
/// found. Splitting this out lets [`usage_for_path`] share ONE `seen` set across
/// the main transcript and every `subagents/*.jsonl` file, so a sub-agent turn
/// that appears both inline (isSidechain) in the main file and in its own
/// sidechain file is billed once — parity with desktop
/// `analyticsBackfill.recomputeSession`, which threads a single Set.
///
/// `force_sidechain` treats EVERY row of `tx` as a sub-agent turn regardless of
/// its own `isSidechain` flag — used for the per-agent `subagents/*.jsonl`
/// files, whose rows all belong to a sub-agent's run and often carry NO
/// `isSidechain` key at all (a sub-agent's own transcript does not know it is a
/// side thread of a parent). Without this, such a row folds as a main-thread
/// turn and clobbers the session's context gauge and reported model with the
/// sub-agent's — exact parity with the TS twin `foldTranscriptFile`, which
/// passes `forceSidechain=true` for every subagent file and computes
/// `sidechain = forceSidechain || row.isSidechain === true`.
fn fold_transcript(
    tx: &Transcript,
    usage: &mut Usage,
    billed: &mut Ledger,
    seen: &mut HashSet<String>,
    peak_context: &mut u64,
    force_sidechain: bool,
) -> bool {
    let mut any = false;
    for m in &tx.messages {
        let flag = |key: &str| m.raw.get(key).and_then(Value::as_bool).unwrap_or(false);
        let sidechain = force_sidechain || flag("isSidechain");
        // A compaction's summary takes the place of what the last request
        // sent, so that request no longer says what the next one costs.
        if !sidechain && flag("isCompactSummary") {
            usage.last_request = None;
        }
        if m.role != "assistant" {
            continue;
        }
        // raw is the full JSONL row; the API message lives at raw.message.
        let Some(msg) = m.raw.get("message") else {
            continue;
        };
        let Some(u) = msg.get("usage") else { continue };
        any = true;

        // Neutralize Claude's `<synthetic>` placeholder (and any `<...>` marker):
        // it is not a real model, so it must not clobber the reported model nor
        // force default pricing — synthetic turns inherit the thread model.
        let raw_model = msg.get("model").and_then(|m| m.as_str());
        let placeholder = raw_model.is_some_and(|m| m.starts_with('<'));
        let row_model = raw_model.filter(|_| !placeholder);

        // Point-in-time context/model: main thread only — a sub-agent's turn
        // must not clobber the session's context gauge or reported model.
        // A placeholder row is skipped outright: it is the CLI answering itself
        // (e.g. "No response requested." to a resume kickoff) with all-zero
        // usage, which is not an observation of the window — folding it in
        // zeroes the gauge and makes a healthy session read as frozen.
        if !sidechain && !placeholder {
            usage.context_tokens = context_tokens_of(u);
            if let Some(model) = row_model {
                usage.model = Some(model.to_string());
            }
            *peak_context = (*peak_context).max(usage.context_tokens);
            usage.peak_context = *peak_context;
            usage.context_limit = context_limit_for(usage.model.as_deref(), *peak_context);
            // Each main-thread row is an API request that read or wrote the
            // session's cached prefix, which is what keeps it warm. Sub-agents
            // run their own prompts and keep only their own caches alive.
            if let Some(at_ms) = super::prompt_cache::row_timestamp_ms(&m.raw) {
                let next = super::prompt_cache::RequestObservation {
                    at_ms,
                    message_id: msg.get("id").and_then(Value::as_str).map(str::to_owned),
                    ttl_seconds: super::prompt_cache::ttl_of(u),
                    context_tokens: usage.context_tokens,
                    model: usage.model.clone(),
                };
                usage.last_request = Some(next.after(usage.last_request.as_ref()));
            }
        }

        // Cumulative cost — once per distinct message id, at the row's own
        // model rates (sub-agents often run a different model). Streamed/replayed
        // blocks without a message.id fall back to the row-level uuid so they are
        // deduped rather than counted repeatedly (parity with the TS backfill).
        let id = msg
            .get("id")
            .and_then(|i| i.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| m.raw.get("uuid").and_then(|u| u.as_str()))
            .unwrap_or("");
        if !id.is_empty() && !seen.insert(id.to_string()) {
            continue;
        }
        billed.add(row_model.or(usage.model.as_deref()), u);
        // The three prompt tiers, kept apart instead of only summed into
        // `context_tokens`. Folded here (after the dedup `continue`) so a
        // replayed message cannot double-count them.
        if let Some(split) = cache_split_of(u) {
            let c = usage.cache.get_or_insert_with(CacheSplit::default);
            c.fresh += split.fresh;
            c.write += split.write;
            c.read += split.read;
        }
    }
    any
}

/// Identity of one file folded into a usage figure: (path, len, mtime as ns).
/// Comparing these is a `stat` apiece, versus reading the file at all — and a
/// transcript that hasn't changed can't have changed its usage.
type FileStamp = (String, u64, i128);

/// How far one file has been folded. `offset` is the end of the last complete
/// line read; `tail` is the bytes just before it, so a file rewritten in place
/// (rather than appended to) is noticed and refolded from scratch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FileCursor {
    path: String,
    offset: u64,
    len: u64,
    mtime: i128,
    tail: Vec<u8>,
}

/// One session's usage fold, resumable: the running totals plus everything the
/// next appended line needs (the shared dedup set, the context high-water
/// mark, the last main-thread request) and where each file was left.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Fold {
    version: u32,
    /// The prompt length [`Ledger`] was split at. Prices are not part of the
    /// fold; where a longer prompt starts to cost more is.
    long_prompt_tokens: u64,
    key: String,
    files: Vec<FileCursor>,
    /// `cost_usd` stays zero in here: [`Fold::usage`] prices `billed`.
    usage: Usage,
    billed: Ledger,
    peak_context: u64,
    last_request: Option<super::prompt_cache::RequestObservation>,
    seen: HashSet<String>,
}

/// Bump when the fold's meaning changes, so persisted folds are rebuilt.
/// 2: tokens per model instead of a priced total.
/// 3: a compaction ends the last request.
const FOLD_VERSION: u32 = 3;
const TAIL_BYTES: u64 = 64;

impl Fold {
    fn new(key: &str) -> Self {
        Self {
            version: FOLD_VERSION,
            long_prompt_tokens: super::pricing::LONG_PROMPT_TOKENS,
            key: key.to_owned(),
            ..Default::default()
        }
    }

    fn valid(&self) -> bool {
        self.version == FOLD_VERSION
            && self.long_prompt_tokens == super::pricing::LONG_PROMPT_TOKENS
    }

    fn current(&self, inputs: &[FileStamp]) -> bool {
        self.files.len() == inputs.len()
            && self
                .files
                .iter()
                .zip(inputs)
                .all(|(f, (p, len, mtime))| f.path == *p && f.len == *len && f.mtime == *mtime)
    }

    /// Whether appending what is new to each file gives the same answer as
    /// folding everything again: same main transcript, every file folded so
    /// far still present and only grown, and the bytes before each cursor
    /// unchanged. New sub-agent files are fine; they fold from their start.
    fn extends_to(&self, inputs: &[FileStamp]) -> bool {
        if !self.valid() {
            return false;
        }
        if let (Some(first), Some((main, _, _))) = (self.files.first(), inputs.first()) {
            if first.path != *main {
                return false;
            }
        }
        self.files.iter().all(|f| {
            inputs
                .iter()
                .any(|(p, len, _)| *p == f.path && *len >= f.offset)
                && read_range(&f.path, f.offset.saturating_sub(TAIL_BYTES), f.offset)
                    .is_some_and(|tail| tail == f.tail)
        })
    }

    /// How many bytes [`Fold::advance`] would read.
    fn unread(&self, inputs: &[FileStamp]) -> u64 {
        inputs
            .iter()
            .map(|(path, len, _)| {
                let folded = self.files.iter().find(|f| f.path == *path);
                len.saturating_sub(folded.map_or(0, |f| f.offset))
            })
            .sum()
    }

    /// Fold every file's unread complete lines, main transcript first.
    fn advance(&mut self, inputs: &[FileStamp]) {
        self.usage.peak_context = self.peak_context;
        self.usage.last_request = self.last_request.take();
        for (ix, (path, len, mtime)) in inputs.iter().enumerate() {
            let cursor = match self.files.iter().position(|f| f.path == *path) {
                Some(at) => at,
                None => {
                    self.files.push(FileCursor {
                        path: path.clone(),
                        ..Default::default()
                    });
                    self.files.len() - 1
                }
            };
            let offset = self.files[cursor].offset;
            if *len > offset {
                if let Some(bytes) = read_range(path, offset, *len) {
                    // Only complete lines: a row still being written is read
                    // whole on the next pass.
                    let complete = bytes
                        .iter()
                        .rposition(|b| *b == b'\n')
                        .map_or(0, |at| at + 1);
                    let text = String::from_utf8_lossy(&bytes[..complete]);
                    // A row can only bill or move the gauge through its
                    // `usage` block, and a compaction's summary ends the last
                    // request; the rest (tool output, which is most of a
                    // transcript's bytes) is never parsed.
                    let counts = |line: &&str| {
                        line.contains("\"usage\"") || line.contains("\"isCompactSummary\"")
                    };
                    let rows: Vec<&str> = text.lines().filter(counts).collect();
                    let tx = Transcript {
                        messages: super::transcript::parse_jsonl(&rows.join("\n")),
                        ..Default::default()
                    };
                    fold_transcript(
                        &tx,
                        &mut self.usage,
                        &mut self.billed,
                        &mut self.seen,
                        &mut self.peak_context,
                        ix > 0,
                    );
                    let end = offset + complete as u64;
                    let from = (complete as u64).saturating_sub(TAIL_BYTES) as usize;
                    let f = &mut self.files[cursor];
                    if complete > 0 {
                        f.tail = bytes[from..complete].to_vec();
                    }
                    f.offset = end;
                }
            }
            let f = &mut self.files[cursor];
            f.len = *len;
            f.mtime = *mtime;
        }
        // Inputs are sorted, and a file that vanished forced a rebuild, so
        // keep the cursor order the same as the inputs'.
        self.files
            .sort_by_key(|f| inputs.iter().position(|(p, _, _)| *p == f.path));
        self.peak_context = self.peak_context.max(self.usage.peak_context);
        self.last_request = self.usage.last_request.clone();
    }

    fn usage(&self) -> Usage {
        let mut usage = self.usage.clone();
        self.billed.price(&mut usage);
        usage.peak_context = self.peak_context;
        usage.last_request = self.last_request.clone();
        // The window table can change between builds; re-resolve rather than
        // trust the one persisted with the fold.
        if usage.model.is_some() || self.peak_context > 0 {
            usage.context_limit = context_limit_for(usage.model.as_deref(), self.peak_context);
        }
        usage
    }
}

fn read_range(path: &str, from: u64, to: u64) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::with_capacity((to - from) as usize);
    file.take(to - from).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == to - from).then_some(bytes)
}

/// FNV-1a: a stable hash for cache file names and fingerprints (std's hasher
/// is not guaranteed stable across builds).
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_from(0xcbf29ce484222325u64, bytes)
}

/// [`fnv1a`] continued from an earlier state: `fnv1a_from(fnv1a(a), b)` is
/// `fnv1a(a ++ b)`.
pub(crate) fn fnv1a_from(state: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(state, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3))
}

/// Memo for [`usage_for_path`], keyed on the main transcript path.
///
/// Every `GET /sessions` re-derives usage for every session, and the hub asks
/// again on every session update. Without this, each ask re-read and fully
/// re-parsed tens of megabytes of transcript; with it, an unchanged session is
/// a `stat` per file and a growing one reads only its new lines.
///
/// Each session's fold has its own lock, held while it is folded: a second ask
/// for the same session waits for that answer instead of reading the
/// transcript again, and asks for other sessions are not held up.
///
/// Bounded because the key space is sessions, not requests; the cap is a
/// backstop against a long-lived daemon accumulating dead sessions' entries.
static USAGE_CACHE: Lazy<Mutex<HashMap<String, FoldSlot>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
type FoldSlot = Arc<Mutex<Option<Fold>>>;
const MAX_USAGE_CACHE: usize = 256;

/// Where folds survive a restart (beside the daemon's database). Unset in
/// tests and one-shot commands, which keep them in memory only.
static USAGE_DIR: once_cell::sync::OnceCell<std::path::PathBuf> = once_cell::sync::OnceCell::new();
/// When each fold was last written, so a busy session is not rewritten on
/// every event. A fold persisted a little behind is still self-consistent:
/// the next start resumes from its cursor and reads the difference.
static PERSISTED: Lazy<Mutex<HashMap<String, std::time::Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
const PERSIST_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
/// Folds not written for this long are dropped from disk, unless their session
/// is still loaded.
const PERSIST_RETENTION: std::time::Duration = std::time::Duration::from_secs(60 * 60 * 24 * 30);

/// Persist usage folds under `dir`, so a restart does not re-read every
/// transcript from its first line. Call once, at daemon start.
pub fn persist_usage_under(dir: std::path::PathBuf) {
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = USAGE_DIR.set(dir);
    }
}

/// Transcripts whose session was deleted from History, and when. A listing
/// that started before the delete still folds them, and must not save them.
static FORGOTTEN: Lazy<Mutex<HashMap<String, std::time::Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
/// Longer than any such listing takes.
const FORGOTTEN_FOR: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Drop what is kept of a transcript's usage, in memory and on disk: its
/// session was deleted from History.
pub fn forget_usage(path: &str) -> std::io::Result<()> {
    {
        let mut forgotten = FORGOTTEN.lock().unwrap_or_else(|p| p.into_inner());
        forgotten.retain(|_, at| at.elapsed() < FORGOTTEN_FOR);
        forgotten.insert(path.to_owned(), std::time::Instant::now());
    }
    let slot = USAGE_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(path);
    // Whoever folds it now saves it before letting go of the slot.
    let _folded = slot
        .as_ref()
        .map(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).take());
    if let Ok(mut persisted) = PERSISTED.lock() {
        persisted.remove(path);
    }
    if let Some(saved) = fold_file(path) {
        crate::store::history::remove_if_there(&saved)?;
    }
    Ok(())
}

fn was_forgotten(path: &str) -> bool {
    FORGOTTEN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(path)
        .is_some_and(|at| at.elapsed() < FORGOTTEN_FOR)
}

/// Drop saved folds past [`PERSIST_RETENTION`]. `loaded` are the transcripts of
/// the sessions still listed: theirs stay however old, or every quiet session
/// would be read from its first line again once a month.
pub fn sweep_persisted_usage<'a>(loaded: impl Iterator<Item = &'a str>) {
    if let Some(dir) = USAGE_DIR.get() {
        sweep_folds(dir, loaded, PERSIST_RETENTION);
    }
}

fn sweep_folds<'a>(
    dir: &std::path::Path,
    loaded: impl Iterator<Item = &'a str>,
    retention: std::time::Duration,
) {
    let keep: HashSet<std::ffi::OsString> = loaded.map(|key| fold_name(key).into()).collect();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > retention);
        if stale && !keep.contains(&entry.file_name()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn fold_name(key: &str) -> String {
    format!("{:016x}.json", fnv1a(key.as_bytes()))
}

fn fold_file(key: &str) -> Option<std::path::PathBuf> {
    Some(USAGE_DIR.get()?.join(fold_name(key)))
}

fn load_fold(key: &str) -> Option<Fold> {
    let fold: Fold = serde_json::from_slice(&std::fs::read(fold_file(key)?).ok()?).ok()?;
    (fold.key == key).then_some(fold)
}

fn store_fold(fold: &Fold, force: bool) {
    let Some(path) = fold_file(&fold.key).filter(|_| !was_forgotten(&fold.key)) else {
        return;
    };
    {
        let Ok(mut persisted) = PERSISTED.lock() else {
            return;
        };
        if !force
            && persisted
                .get(&fold.key)
                .is_some_and(|at| at.elapsed() < PERSIST_EVERY)
        {
            return;
        }
        if persisted.len() >= MAX_USAGE_CACHE {
            persisted.clear();
        }
        persisted.insert(fold.key.clone(), std::time::Instant::now());
    }
    let Ok(bytes) = serde_json::to_vec(fold) else {
        return;
    };
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The main transcript plus each `subagents/*.jsonl`, with their current
/// (len, mtime). Any change to any of them invalidates the memo — including a
/// file shrinking, which a length-only check would miss on a rewritten
/// transcript.
fn usage_inputs(path: &str) -> Vec<FileStamp> {
    let mut stamps: Vec<FileStamp> = Vec::new();
    let mut stamp = |p: String| {
        if let Ok(md) = std::fs::metadata(&p) {
            let mtime = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i128)
                .unwrap_or(0);
            stamps.push((p, md.len(), mtime));
        }
    };
    stamp(path.to_string());
    if let Some(stem) = path.strip_suffix(".jsonl") {
        if let Ok(rd) = std::fs::read_dir(format!("{stem}/subagents")) {
            let mut subs: Vec<String> = rd
                .flatten()
                .map(|ent| ent.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
                .filter_map(|p| p.to_str().map(str::to_string))
                .collect();
            // read_dir order is unspecified; sort so the fingerprint is stable.
            subs.sort();
            for p in subs {
                stamp(p);
            }
        }
    }
    stamps
}

/// Compute usage for a session given its `transcript_path`. Returns a zeroed
/// default if the path is `None`, the file doesn't exist, or contains no
/// assistant usage blocks.
///
/// Sub-agent transcripts (`<transcript-stem>/subagents/*.jsonl` — where
/// current Claude Code writes Task/teammate agents) fold in as cost/spend
/// only: their rows are `isSidechain`, so [`from_transcript`] keeps them off
/// the context gauge automatically.
///
/// ONE shared dedup set (and peak-context high-water mark) across the main
/// transcript and every `subagents/*.jsonl` file: a sub-agent turn that
/// appears both inline (isSidechain) in the main file and in its own sidechain
/// file must be billed once, not twice — parity with the desktop
/// analyticsBackfill.recomputeSession which threads a single Set. Every
/// `subagents/*.jsonl` row is forced sidechain so its turns count toward cost
/// but never move the session's context gauge or reported model (parity with
/// TS `recomputeSession`, which folds these with `forceSidechain=true`).
///
/// The fold is incremental: appended lines are folded onto the saved state,
/// and only a rewritten, shrunk or vanished file folds everything again. Prices
/// are applied to the folded tokens on each read.
pub fn usage_for_path(transcript_path: Option<&str>) -> Usage {
    transcript_path
        .and_then(|path| fold_path(path, None))
        .unwrap_or_default()
}

/// The fold behind [`usage_for_path`]. `None` only with a `budget`: see
/// [`usage_for_session_within`].
fn fold_path(path: &str, budget: Option<&mut u64>) -> Option<Usage> {
    // A confinement refusal is otherwise invisible here: the session just
    // reports zero cost and zero tokens forever. Name the path, so someone
    // staring at a session that bills nothing has a thread to pull.
    if !super::transcript::path_is_allowed(std::path::Path::new(path)) {
        tracing::warn!(
            transcript = %path,
            "transcript is outside every known transcript root — this session's usage will read as zero"
        );
        return Some(Usage::default());
    }

    let slot = {
        let mut cache = USAGE_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= MAX_USAGE_CACHE && !cache.contains_key(path) {
            cache.clear();
        }
        cache.entry(path.to_owned()).or_default().clone()
    };
    let mut slot = match (slot.try_lock(), &budget) {
        (Ok(held), _) => held,
        (Err(TryLockError::Poisoned(p)), _) => p.into_inner(),
        (Err(TryLockError::WouldBlock), Some(_)) => return None,
        (Err(TryLockError::WouldBlock), None) => slot.lock().unwrap_or_else(|p| p.into_inner()),
    };
    // Stamped under the lock: whoever held it may have folded lines an
    // earlier look would not have seen yet.
    let inputs = usage_inputs(path);
    if inputs.is_empty() {
        return Some(Usage::default());
    }
    // Taken out while folding, so a panic part way leaves nothing half folded.
    let cached = slot.take();
    let from_disk = cached.is_none();
    let mut fold = cached.or_else(|| load_fold(path)).unwrap_or_default();
    if !(fold.valid() && fold.current(&inputs)) {
        if !fold.extends_to(&inputs) {
            fold = Fold::new(path);
        }
        if let Some(budget) = budget {
            let unread = fold.unread(&inputs);
            if unread > *budget {
                *slot = Some(fold);
                return None;
            }
            *budget -= unread;
        }
        fold.advance(&inputs);
        store_fold(&fold, from_disk);
    }
    let usage = fold.usage();
    *slot = Some(fold);
    Some(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::transcript::TranscriptMessage;

    // ── helpers ──────────────────────────────────────────────────────────────

    /// Build a TranscriptMessage whose raw field looks like a real JSONL row.
    fn assistant_msg(
        id: &str,
        model: &str,
        input: u64,
        cache_write: u64,
        cache_read: u64,
        output: u64,
    ) -> TranscriptMessage {
        TranscriptMessage {
            role: "assistant".into(),
            content: Value::Null,
            raw: serde_json::json!({
                "type": "assistant",
                "message": {
                    "id": id,
                    "model": model,
                    "usage": {
                        "input_tokens": input,
                        "cache_creation_input_tokens": cache_write,
                        "cache_read_input_tokens": cache_read,
                        "output_tokens": output
                    }
                }
            }),
        }
    }

    fn user_msg() -> TranscriptMessage {
        TranscriptMessage {
            role: "user".into(),
            content: serde_json::json!("hi"),
            raw: serde_json::json!({"type": "user", "message": {"role": "user", "content": "hi"}}),
        }
    }

    fn tx(messages: Vec<TranscriptMessage>) -> Transcript {
        Transcript {
            path: None,
            messages,
        }
    }

    // ── pricing pin tests (mirror modelUsage.test.ts) ────────────────────────

    /// opus (4.5+): $5/M in, $25/M out
    #[test]
    fn pricing_opus_in5_out25() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-4-8",
            1_000_000,
            0,
            0,
            1_000_000,
        )]);
        let u = from_transcript(&t).unwrap();
        // 1M input * $5 + 1M output * $25 = $30
        assert!((u.cost_usd - 30.0).abs() < 1e-9, "opus cost={}", u.cost_usd);
    }

    /// fable: $10/M in, $50/M out
    #[test]
    fn pricing_fable_in10_out50() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-fable-5",
            1_000_000,
            0,
            0,
            1_000_000,
        )]);
        let u = from_transcript(&t).unwrap();
        // 1M input * $10 + 1M output * $50 = $60
        assert!(
            (u.cost_usd - 60.0).abs() < 1e-9,
            "fable cost={}",
            u.cost_usd
        );
    }

    /// legacy opus 4.1/4.0: $15/M in, $75/M out (longest-prefix wins)
    #[test]
    fn pricing_legacy_opus_in15_out75() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-4-1-20250805",
            1_000_000,
            0,
            0,
            1_000_000,
        )]);
        let u = from_transcript(&t).unwrap();
        assert!(
            (u.cost_usd - 90.0).abs() < 1e-9,
            "legacy opus cost={}",
            u.cost_usd
        );
    }

    /// sonnet: $3/M in, $15/M out
    #[test]
    fn pricing_sonnet_in3_out15() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-sonnet-4-6",
            1_000_000,
            0,
            0,
            1_000_000,
        )]);
        let u = from_transcript(&t).unwrap();
        // 1M input * $3 + 1M output * $15 = $18
        assert!(
            (u.cost_usd - 18.0).abs() < 1e-9,
            "sonnet cost={}",
            u.cost_usd
        );
    }

    /// haiku: $1/M in, $5/M out
    #[test]
    fn pricing_haiku_in1_out5() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-haiku-3-5",
            1_000_000,
            0,
            0,
            1_000_000,
        )]);
        let u = from_transcript(&t).unwrap();
        // 1M input * $1 + 1M output * $5 = $6
        assert!((u.cost_usd - 6.0).abs() < 1e-9, "haiku cost={}", u.cost_usd);
    }

    /// default/unknown model → falls back to sonnet rates ($3/$15)
    #[test]
    fn pricing_unknown_model_uses_default_3_15() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-unknown-future",
            1_000_000,
            0,
            0,
            1_000_000,
        )]);
        let u = from_transcript(&t).unwrap();
        // default = $3/$15 → $18
        assert!(
            (u.cost_usd - 18.0).abs() < 1e-9,
            "default cost={}",
            u.cost_usd
        );
    }

    /// The guess is told apart from what has a price, and Claude's own total
    /// still raises the latter.
    #[test]
    fn tokens_without_a_known_price_are_told_apart() {
        let t = tx(vec![
            assistant_msg("m1", "claude-opus-5-6", 1_000_000, 0, 0, 0),
            assistant_msg("m2", "glm-9", 600_000, 100_000, 200_000, 100_000),
        ]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.unpriced_tokens, Some(1_000_000));
        assert_eq!(u.priced_cost_usd, Some(4.0));
        assert!(u.cost_usd > 4.0);
        let priced = from_transcript(&tx(vec![assistant_msg(
            "m1",
            "claude-opus-5-6",
            1_000_000,
            0,
            0,
            0,
        )]))
        .unwrap();
        assert_eq!(
            (priced.unpriced_tokens, priced.priced_cost_usd),
            (None, None)
        );
    }

    /// Writes with no TTL split: the documented fallback is the 1-hour rate.
    ///
    /// `assistant_msg` builds a usage block with no `cache_creation`, which is
    /// exactly the turn that cannot say which lifetime it bought. This test used
    /// to assert $3.75 (the 5-minute rate) because that rate was hardcoded; the
    /// fallback is now the dearer one, because a cost that reads lower than the
    /// bill is the failure this whole change exists to remove.
    #[test]
    fn pricing_cache_write_without_ttl_split_falls_back_to_1h() {
        // sonnet: input=$3/M, so a 2× write = $6/M.
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-sonnet-4-6",
            0,
            1_000_000,
            0,
            0,
        )]);
        let u = from_transcript(&t).unwrap();
        assert!(
            (u.cost_usd - 6.0).abs() < 1e-9,
            "cache-write cost={}",
            u.cost_usd
        );
    }

    /// cache-read multiplier: 0.1× input rate
    #[test]
    fn pricing_cache_read_0_1x() {
        // sonnet: input=$3/M, so cache-read = $0.30/M
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-sonnet-4-6",
            0,
            0,
            1_000_000,
            0,
        )]);
        let u = from_transcript(&t).unwrap();
        assert!(
            (u.cost_usd - 0.30).abs() < 1e-9,
            "cache-read cost={}",
            u.cost_usd
        );
    }

    /// A turn whose cache writes carry a TTL split, for the multiplier tests.
    fn assistant_msg_ttl(
        id: &str,
        model: &str,
        cache_write: u64,
        ephemeral_5m: Option<u64>,
        ephemeral_1h: Option<u64>,
    ) -> TranscriptMessage {
        let mut usage = serde_json::json!({
            "input_tokens": 0,
            "cache_creation_input_tokens": cache_write,
            "cache_read_input_tokens": 0,
            "output_tokens": 0
        });
        // Both absent ⇒ no `cache_creation` block at all. That absence is the
        // no-split case and must not be faked with zeros: a pair of zeros is a
        // turn that split its writes and wrote none, which is a different turn.
        if ephemeral_5m.is_some() || ephemeral_1h.is_some() {
            let mut cc = serde_json::Map::new();
            if let Some(v) = ephemeral_5m {
                cc.insert("ephemeral_5m_input_tokens".into(), v.into());
            }
            if let Some(v) = ephemeral_1h {
                cc.insert("ephemeral_1h_input_tokens".into(), v.into());
            }
            usage["cache_creation"] = Value::Object(cc);
        }
        TranscriptMessage {
            role: "assistant".into(),
            content: Value::Null,
            raw: serde_json::json!({
                "type": "assistant",
                "message": { "id": id, "model": model, "usage": usage }
            }),
        }
    }

    /// THE BUG. A 1-hour cache write bills at 2× the input rate, not 1.25×.
    /// This project's sessions are almost entirely 1-hour, so the hardcoded
    /// 1.25× understated the write component of every displayed cost.
    #[test]
    fn pricing_cache_write_1h_is_2x() {
        // opus: input=$5/M ⇒ 1-hour write = $10/M.
        let t = tx(vec![assistant_msg_ttl(
            "m1",
            "claude-opus-4-8",
            1_000_000,
            Some(0),
            Some(1_000_000),
        )]);
        let u = from_transcript(&t).unwrap();
        assert!(
            (u.cost_usd - 10.0).abs() < 1e-9,
            "1h cache-write cost={}",
            u.cost_usd
        );
    }

    /// A 5-minute cache write bills at 1.25x, the rate that used to be applied
    /// to every write regardless of lifetime.
    #[test]
    fn pricing_cache_write_5m_is_1_25x() {
        let t = tx(vec![assistant_msg_ttl(
            "m1",
            "claude-opus-4-8",
            1_000_000,
            Some(1_000_000),
            Some(0),
        )]);
        let u = from_transcript(&t).unwrap();
        assert!(
            (u.cost_usd - 6.25).abs() < 1e-9,
            "5m cache-write cost={}",
            u.cost_usd
        );
    }

    /// A turn carrying both lifetimes pays each portion at its own rate. No
    /// single blended multiplier reproduces this, which is why the split is read
    /// rather than a rate being chosen for the turn as a whole.
    #[test]
    fn pricing_cache_write_mixed_ttl_prices_each_portion() {
        let t = tx(vec![assistant_msg_ttl(
            "m1",
            "claude-opus-4-8",
            1_000_000,
            Some(400_000),
            Some(600_000),
        )]);
        let u = from_transcript(&t).unwrap();
        // 400k * $6.25/M + 600k * $10/M = $2.50 + $6.00.
        assert!(
            (u.cost_usd - 8.5).abs() < 1e-9,
            "mixed cache-write cost={}",
            u.cost_usd
        );
    }

    /// Writes the TTL split does not account for take the same 1-hour fallback
    /// as a turn with no split at all.
    #[test]
    fn pricing_cache_write_unattributed_remainder_falls_back_to_1h() {
        let t = tx(vec![assistant_msg_ttl(
            "m1",
            "claude-opus-4-8",
            1_000_000,
            Some(250_000),
            Some(250_000),
        )]);
        let u = from_transcript(&t).unwrap();
        // 250k * $6.25/M + 250k * $10/M + the unattributed 500k * $10/M.
        assert!(
            (u.cost_usd - 9.0625).abs() < 1e-9,
            "unattributed cache-write cost={}",
            u.cost_usd
        );
    }

    /// The cache-multiplier half of `contracts/model-pricing-cases.json`, which
    /// a TS test (modelPricingContract.test.ts) reads row for row. This is the
    /// drift guard between `turn_cost_usd` here and `turnCostUSD` there.
    #[test]
    fn matches_shared_cache_multiplier_contract() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Case {
            name: String,
            model: String,
            cache_write_tokens: u64,
            ephemeral5m: Option<u64>,
            ephemeral1h: Option<u64>,
            cache_read_tokens: Option<u64>,
            input_tokens: Option<u64>,
            output_tokens: Option<u64>,
            #[serde(rename = "expectedUSD")]
            expected_usd: f64,
            #[allow(dead_code)]
            note: String,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Contract {
            cache_multiplier_cases: Vec<Case>,
        }

        const FIXTURE: &str = include_str!("../../../../contracts/model-pricing-cases.json");
        let contract: Contract =
            serde_json::from_str(FIXTURE).expect("model-pricing-cases.json parses");
        assert!(
            contract.cache_multiplier_cases.len() >= 9,
            "cacheMultiplierCases lost rows: {}",
            contract.cache_multiplier_cases.len()
        );
        for case in &contract.cache_multiplier_cases {
            let mut usage = serde_json::json!({
                "input_tokens": case.input_tokens.unwrap_or(0),
                "cache_creation_input_tokens": case.cache_write_tokens,
                "cache_read_input_tokens": case.cache_read_tokens.unwrap_or(0),
                "output_tokens": case.output_tokens.unwrap_or(0),
            });
            if case.ephemeral5m.is_some() || case.ephemeral1h.is_some() {
                let mut cc = serde_json::Map::new();
                if let Some(v) = case.ephemeral5m {
                    cc.insert("ephemeral_5m_input_tokens".into(), v.into());
                }
                if let Some(v) = case.ephemeral1h {
                    cc.insert("ephemeral_1h_input_tokens".into(), v.into());
                }
                usage["cache_creation"] = Value::Object(cc);
            }
            let got = turn_cost_usd(Some(&case.model), &usage);
            assert!(
                (got - case.expected_usd).abs() < 1e-9,
                "{}: expected ${}, got ${got}",
                case.name,
                case.expected_usd
            );
        }
    }

    /// The three prompt tiers survive the fold as distinct numbers, and a
    /// provider that reports none of them yields `None` rather than three zeros.
    #[test]
    fn cache_split_is_carried_and_absent_when_unreported() {
        let t = tx(vec![
            assistant_msg("m1", "claude-opus-4-8", 10, 400, 90, 5),
            assistant_msg("m2", "claude-opus-4-8", 2, 100, 900, 7),
        ]);
        let c = from_transcript(&t).unwrap().cache.expect("cache split");
        assert_eq!(c.fresh, 12);
        assert_eq!(c.write, 500);
        assert_eq!(c.read, 990);

        // A turn with no cache fields at all reports nothing, not zero.
        let bare = TranscriptMessage {
            role: "assistant".into(),
            content: Value::Null,
            raw: serde_json::json!({
                "type": "assistant",
                "message": {
                    "id": "m1",
                    "model": "claude-opus-4-8",
                    "usage": { "input_tokens": 10, "output_tokens": 5 }
                }
            }),
        };
        assert!(from_transcript(&tx(vec![bare])).unwrap().cache.is_none());
    }

    /// WAS the 200k→1M promotion: context over 200_000 ⇒ the window must be 1M.
    ///
    /// It is now the DRIFT ALARM. The observation is the same and it is still
    /// worth acting on — this session demonstrably holds more than the table
    /// says its model can — but the conclusion "therefore it is 1M" was a guess,
    /// and the transcript alone cannot tell 1M from 500k from a table that is
    /// simply stale. So the window goes UNKNOWN (the meter hides) and the daemon
    /// logs which model it was wrong about, rather than silently substituting a
    /// number that only happened to be right while 1M was the only other option.
    ///
    /// The real 1M sessions are covered from token zero now, off the requested
    /// model — see `resolve_window_reads_1m_off_the_requested_model`.
    #[test]
    fn context_beyond_the_known_window_disarms_it_rather_than_promoting() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-4-8",
            250_000,
            0,
            0,
            10,
        )]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.context_tokens, 250_000);
        assert_eq!(u.context_limit, None, "unknown, not a guessed 1M");
    }

    /// Fable/Mythos are 1M-native — the limit must be 1M from the first turn,
    /// not only after the observed context crosses the 200K promotion gate.
    #[test]
    fn context_window_fable_is_1m_native() {
        let t = tx(vec![assistant_msg("m1", "claude-fable-5", 1_000, 0, 0, 10)]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.context_limit, Some(1_000_000));
    }

    /// The regression: a `opus[1m]` session under 200k reported a 200k window,
    /// so every context gauge (and every `list_agents` row) read ~5× too full
    /// until the session actually crossed 200k. The spawn request carries the
    /// `[1m]` marker the transcript's model id drops — resolve from it.
    #[test]
    fn resolve_window_reads_1m_off_the_requested_model() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-5",
            190_000,
            0,
            0,
            10,
        )]);
        let mut u = from_transcript(&t).unwrap();
        assert_eq!(
            u.context_limit,
            Some(200_000),
            "transcript alone cannot tell"
        );
        u.resolve_window(None, Some("opus[1m]"));
        assert_eq!(u.context_limit, Some(1_000_000));
    }

    /// The provider's own window is a fact and outranks every inference,
    /// including the `[1m]` marker on the model the session asked for. A user
    /// who picked `opus[1m]` and got a 200k session must see 200k.
    #[test]
    fn resolve_window_prefers_the_reported_window() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-5",
            120_000,
            0,
            0,
            10,
        )]);
        let mut u = from_transcript(&t).unwrap();
        u.resolve_window(Some(200_000), Some("opus[1m]"));
        assert_eq!(u.context_limit, Some(200_000));
    }

    /// ...but only while the report is consistent with what the session is
    /// observed to hold. A provider claiming 200k for a session sitting on 300k
    /// is not a fact, it is a contradiction, and the alarm disarms it too —
    /// leaving, here, nothing else to believe (an unmarked request says
    /// nothing, and the table's own 200k is disproved by the same observation).
    #[test]
    fn a_reported_window_the_session_has_outgrown_is_disarmed() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-5",
            300_000,
            0,
            0,
            10,
        )]);
        let mut u = from_transcript(&t).unwrap();
        u.resolve_window(Some(200_000), None);
        assert_eq!(u.context_limit, None);
    }

    /// THE LIVE 1M WORKER. Same contradiction, but this session was SPAWNED
    /// `opus[1m]`, and disarming the provider's 200k must not throw that away:
    /// 300k disproves 200k and says nothing at all about 1M. This case was
    /// reported as `None` — an unknown window — which is what made a healthy 1M
    /// worker draw a pegged 100% context bar on every surface in the app.
    #[test]
    fn a_disproved_report_falls_through_to_the_1m_marker() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-5",
            300_000,
            0,
            0,
            10,
        )]);
        let mut u = from_transcript(&t).unwrap();
        u.resolve_window(Some(200_000), Some("opus[1m]"));
        assert_eq!(u.context_limit, Some(1_000_000));
    }

    /// The fix must not default everything to 1M: an unmarked request says
    /// nothing about the window, and a genuinely-200k session must keep
    /// reporting 200k or a real approaching limit would be hidden.
    #[test]
    fn resolve_window_leaves_a_200k_session_alone() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-opus-5",
            190_000,
            0,
            0,
            10,
        )]);
        let mut u = from_transcript(&t).unwrap();
        u.resolve_window(None, Some("opus"));
        assert_eq!(u.context_limit, Some(200_000));
        // A zero/absent reported window is "unknown", not "no window".
        u.resolve_window(Some(0), None);
        assert_eq!(u.context_limit, Some(200_000));
    }

    /// A coarse requested alias must not lower a window the table already knows
    /// is bigger. `opus` says NOTHING (it is not a marker), so a Fable session
    /// keeps its 1M — the marker rank only fires on a string that names a window.
    #[test]
    fn resolve_window_never_lowers_a_1m_native_model() {
        let t = tx(vec![assistant_msg("m1", "claude-fable-5", 1_000, 0, 0, 10)]);
        let mut u = from_transcript(&t).unwrap();
        u.resolve_window(None, Some("opus"));
        assert_eq!(u.context_limit, Some(1_000_000));
    }

    /// At exactly 200_000 tokens the limit stays 200_000.
    #[test]
    fn context_window_at_200k_stays_200k() {
        let t = tx(vec![assistant_msg(
            "m1",
            "claude-sonnet-4-6",
            200_000,
            0,
            0,
            0,
        )]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.context_limit, Some(200_000));
    }

    /// Claude's `<synthetic>` placeholder model must be neutralized (parity with
    /// analyticsBackfill.ts `if (rowModel?.startsWith('<')) rowModel = null`).
    #[test]
    fn synthetic_placeholder_model_is_neutralized() {
        let t = tx(vec![
            assistant_msg("m1", "claude-opus-4-8", 1_000, 0, 0, 500),
            assistant_msg("m2", "<synthetic>", 0, 0, 0, 2_000),
        ]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(
            u.model.as_deref(),
            Some("claude-opus-4-8"),
            "synthetic row must not clobber the reported model"
        );
        // opus: $5/M in, $25/M out. m1 = 1000*5 + 500*25; synthetic m2 = 2000 out at opus $25/M.
        let expected = (1_000.0 * 5.0 + 500.0 * 25.0 + 2_000.0 * 25.0) / 1_000_000.0;
        assert!(
            (u.cost_usd - expected).abs() < 1e-12,
            "cost={} expected={} (synthetic turn should bill at opus $25/M, not sonnet $15/M)",
            u.cost_usd,
            expected
        );
    }

    /// ...and it must not zero the CONTEXT GAUGE either. The CLI answers a
    /// resume kickoff with a local `<synthetic>` row carrying all-zero usage;
    /// folding that in reported a healthy 96k-token session at 0 tokens on a
    /// `<synthetic>` model, which reads exactly like a wedged worker. A
    /// placeholder's zeros are not an observation of the window.
    #[test]
    fn synthetic_placeholder_does_not_zero_the_context_gauge() {
        let t = tx(vec![
            assistant_msg("m1", "claude-opus-4-8", 90_000, 0, 6_683, 500),
            assistant_msg("m2", "<synthetic>", 0, 0, 0, 0),
        ]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(
            u.context_tokens, 96_683,
            "a placeholder row must leave the last real turn's context standing"
        );
        assert_eq!(u.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(u.context_limit, Some(200_000));
    }

    /// The peak is a SESSION-level fact, so the drift alarm must not un-fire the
    /// moment auto-compaction drops the latest turn back under the window. Once
    /// this session has been seen holding 250k, a claim that it holds 200k is
    /// disproved for good — it does not become believable again at 180k.
    ///
    /// (Was `context_window_1m_promotion_survives_compaction`: the same
    /// session-peak property, back when the conclusion was "therefore 1M".)
    #[test]
    fn the_drift_alarm_survives_compaction() {
        let t = tx(vec![
            assistant_msg("m1", "claude-opus-4-8", 250_000, 0, 0, 10),
            user_msg(),
            assistant_msg("m2", "claude-opus-4-8", 180_000, 0, 0, 10),
        ]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.context_tokens, 180_000, "gauge reflects latest turn");
        assert_eq!(
            u.context_limit, None,
            "the peak disproved the window; compaction does not re-prove it"
        );
    }

    /// per-message-id dedup: duplicate id must be counted only once
    #[test]
    fn per_message_id_dedup() {
        let t = tx(vec![
            user_msg(),
            assistant_msg("m1", "claude-sonnet-4-6", 100, 0, 1_000, 50),
            assistant_msg("m1", "claude-sonnet-4-6", 100, 0, 1_000, 50), // dup → skip
            assistant_msg("m2", "claude-sonnet-4-6", 200, 0, 5_000, 80),
        ]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.model.as_deref(), Some("claude-sonnet-4-6"));
        // context = last turn's input + cache_read
        assert_eq!(u.context_tokens, 200 + 5_000);
        assert_eq!(u.context_limit, Some(200_000));
        // cost from m1 (once) + m2, sonnet rates (3 in / 15 out per Mtok, cache-read 0.1×)
        let expected = ((100.0 * 3.0 + 1_000.0 * 0.3 + 50.0 * 15.0)
            + (200.0 * 3.0 + 5_000.0 * 0.3 + 80.0 * 15.0))
            / 1_000_000.0;
        assert!(
            (u.cost_usd - expected).abs() < 1e-12,
            "cost={} expected={}",
            u.cost_usd,
            expected
        );
    }

    /// Streamed blocks of one logical message that carry a row-level `uuid`
    /// but NO `message.id` must be deduped by the row uuid — matching the TS
    /// backfill (`msg.id || row.uuid`). Otherwise the daemon counts the cost
    /// on every occurrence and diverges from the desktop path.
    #[test]
    fn dedup_falls_back_to_row_uuid_when_message_id_absent() {
        fn assistant_no_id(uuid: &str, model: &str, input: u64, output: u64) -> TranscriptMessage {
            TranscriptMessage {
                role: "assistant".into(),
                content: Value::Null,
                raw: serde_json::json!({
                    "type": "assistant",
                    "uuid": uuid,
                    "message": {
                        // no "id" field
                        "model": model,
                        "usage": {
                            "input_tokens": input,
                            "cache_creation_input_tokens": 0,
                            "cache_read_input_tokens": 0,
                            "output_tokens": output
                        }
                    }
                }),
            }
        }

        // Two streamed blocks of the SAME message (same row uuid, no message.id).
        let t = tx(vec![
            assistant_no_id("row-uuid-1", "claude-opus-4-8", 1_000_000, 1_000_000),
            assistant_no_id("row-uuid-1", "claude-opus-4-8", 1_000_000, 1_000_000),
        ]);
        let u = from_transcript(&t).unwrap();
        // Counted ONCE: 1M in * $5 + 1M out * $25 = $30 (not $60).
        assert!(
            (u.cost_usd - 30.0).abs() < 1e-9,
            "expected row-uuid dedup => $30, got {}",
            u.cost_usd
        );
    }

    /// Sub-agent (isSidechain) turns: cost counts at the sub-agent's own model
    /// rates, but context/model stay pinned to the main thread's last turn.
    #[test]
    fn sidechain_cost_counts_but_context_stays_main_thread() {
        let mut side = assistant_msg("sub1", "claude-haiku-4-5", 1_000_000, 0, 0, 1_000_000);
        side.raw["isSidechain"] = serde_json::json!(true);
        let t = tx(vec![
            assistant_msg("m1", "claude-fable-5", 1_000, 0, 0, 500),
            side, // runs after the main turn — must not clobber context/model
        ]);
        let u = from_transcript(&t).unwrap();
        assert_eq!(u.model.as_deref(), Some("claude-fable-5"));
        assert_eq!(u.context_tokens, 1_000, "sidechain must not move the gauge");
        // main fable turn (1k in, 500 out) + sidechain haiku turn (1M in, 1M out at $1/$5)
        let expected = (1_000.0 * 10.0 + 500.0 * 50.0) / 1_000_000.0 + (1.0 + 5.0);
        assert!(
            (u.cost_usd - expected).abs() < 1e-9,
            "cost={} expected={}",
            u.cost_usd,
            expected
        );
    }

    /// No assistant messages → None
    #[test]
    fn none_without_assistant_usage() {
        let t = tx(vec![user_msg()]);
        assert!(from_transcript(&t).is_none());
    }

    /// Empty transcript → None
    #[test]
    fn none_for_empty_transcript() {
        let t = tx(vec![]);
        assert!(from_transcript(&t).is_none());
    }

    /// usage_for_path with None → zeroed Usage
    #[test]
    fn usage_for_path_none_returns_default() {
        let u = usage_for_path(None);
        assert_eq!(u.context_tokens, 0);
        assert_eq!(u.cost_usd, 0.0);
        assert!(u.model.is_none());
    }

    /// usage_for_path with non-existent path → zeroed Usage (no panic)
    #[test]
    fn usage_for_path_missing_file_returns_default() {
        let u = usage_for_path(Some("/nonexistent/path/session.jsonl"));
        assert_eq!(u.context_tokens, 0);
        assert_eq!(u.cost_usd, 0.0);
    }

    /// idx 19: a sub-agent assistant turn that appears BOTH inline in the main
    /// transcript (isSidechain) and in a `subagents/*.jsonl` file must be billed
    /// once — the main fold and each subagent fold must share ONE dedup set
    /// (parity with desktop analyticsBackfill.recomputeSession). Regression: the
    /// daemon used a fresh `seen` per file and double-counted the echoed turn.
    #[test]
    fn subagent_turn_echoed_into_main_is_not_double_counted() {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "wks-usage-dedup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // `read_at` reads only inside known transcript roots (see transcript.rs).
        super::super::transcript::allow_root(&dir);

        // One assistant row: opus, 1M output → $25. isSidechain so it never
        // touches the context gauge.
        let row = serde_json::json!({
            "type": "assistant",
            "isSidechain": true,
            "message": {
                "id": "sub-abc",
                "model": "claude-opus-4-8",
                "usage": {
                    "input_tokens": 0,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 1_000_000
                }
            }
        });
        let line = serde_json::to_string(&row).unwrap();

        // The SAME row id lives inline in the main transcript AND in a subagent
        // sidechain file next to it (`<stem>/subagents/agent1.jsonl`).
        let main_path = dir.join("session.jsonl");
        std::fs::write(&main_path, format!("{line}\n")).unwrap();
        let sub_dir = dir.join("session").join("subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(sub_dir.join("agent1.jsonl"), format!("{line}\n")).unwrap();

        let u = usage_for_path(Some(main_path.to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&dir);

        // Shared dedup ⇒ counted ONCE ($25), not twice ($50).
        assert!(
            (u.cost_usd - 25.0).abs() < 1e-9,
            "subagent turn echoed into main double-counted: cost={} (expected $25)",
            u.cost_usd
        );
    }

    /// A `subagents/*.jsonl` file is a sub-agent's OWN transcript and its rows
    /// carry no `isSidechain` key (the sub-agent doesn't know it is a side
    /// thread of a parent). Folding such a file must still keep those turns off
    /// the session's context gauge and reported model — otherwise the last
    /// sub-agent turn clobbers both. Parity with the TS twin
    /// `analyticsBackfill.recomputeSession`, which folds every subagent file
    /// with `forceSidechain=true`. Regression: the Rust fold honored the missing
    /// per-row flag as `false` and treated the subagent turn as main-thread.
    #[test]
    fn subagent_file_without_sidechain_flag_does_not_clobber_context() {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "wks-usage-subforce-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        super::super::transcript::allow_root(&dir);

        // Main transcript: sonnet (200k-native), small context.
        let main_row = serde_json::json!({
            "type": "assistant",
            "message": {
                "id": "main-1",
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input_tokens": 1_000,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 10
                }
            }
        });
        // Subagent's OWN file — big context, different model, NO isSidechain key.
        let sub_row = serde_json::json!({
            "type": "assistant",
            "message": {
                "id": "sub-1",
                "model": "claude-haiku-4-5",
                "usage": {
                    "input_tokens": 500_000,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": 10
                }
            }
        });

        let main_path = dir.join("session.jsonl");
        std::fs::write(
            &main_path,
            format!("{}\n", serde_json::to_string(&main_row).unwrap()),
        )
        .unwrap();
        let sub_dir = dir.join("session").join("subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(
            sub_dir.join("agent1.jsonl"),
            format!("{}\n", serde_json::to_string(&sub_row).unwrap()),
        )
        .unwrap();

        let u = usage_for_path(Some(main_path.to_str().unwrap()));
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            u.context_tokens, 1_000,
            "subagent file turn clobbered the context gauge (expected main-thread 1000)"
        );
        assert_eq!(
            u.model.as_deref(),
            Some("claude-sonnet-4-6"),
            "subagent file turn clobbered the reported model"
        );
        assert_eq!(
            u.context_limit,
            Some(200_000),
            "a subagent file's 500k context is not the MAIN thread's peak: it must \
             neither promote the window (the old bug) nor trip the drift alarm \
             (the new one), because the parent never held those tokens"
        );
    }

    // ── value-based API (same shape as wks-tui) ──────────────────────────────

    fn assistant_value(id: &str, model: &str, input: u64, cache_read: u64, output: u64) -> Value {
        serde_json::json!({
            "role": "assistant",
            "raw": {"message": {
                "id": id, "model": model,
                "usage": {"input_tokens": input, "cache_read_input_tokens": cache_read,
                          "output_tokens": output}
            }}
        })
    }

    #[test]
    fn value_api_folds_usage_from_transcript() {
        let tx = serde_json::json!({"messages": [
            {"role": "user", "content": "hi"},
            assistant_value("m1", "claude-sonnet-4-6", 100, 1000, 50),
            assistant_value("m1", "claude-sonnet-4-6", 100, 1000, 50), // dup id — cost once
            assistant_value("m2", "claude-sonnet-4-6", 200, 5000, 80),
        ]});
        let u = from_transcript_value(&tx).unwrap();
        assert_eq!(u.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(u.context_tokens, 200 + 5000);
        assert_eq!(u.context_limit, Some(200_000));
        let expected = ((100.0 * 3.0 + 1000.0 * 0.3 + 50.0 * 15.0)
            + (200.0 * 3.0 + 5000.0 * 0.3 + 80.0 * 15.0))
            / 1_000_000.0;
        assert!((u.cost_usd - expected).abs() < 1e-12);
    }

    /// Parity with `context_beyond_the_known_window_disarms_it_rather_than_promoting`
    /// on the value-shaped API: over the known window ⇒ unknown, not a guessed 1M.
    #[test]
    fn value_api_disarms_a_window_the_session_has_outgrown() {
        let tx = serde_json::json!({"messages": [
            assistant_value("m1", "claude-opus-4-8", 250_000, 0, 10),
        ]});
        let u = from_transcript_value(&tx).unwrap();
        assert_eq!(u.context_limit, None);
    }

    #[test]
    fn value_api_ignores_synthetic_placeholder_rows() {
        let tx = serde_json::json!({"messages": [
            assistant_value("m1", "claude-sonnet-4-6", 200, 5_000, 80),
            assistant_value("m2", "<synthetic>", 0, 0, 0),
        ]});
        let u = from_transcript_value(&tx).unwrap();
        assert_eq!(u.context_tokens, 200 + 5_000);
        assert_eq!(u.model.as_deref(), Some("claude-sonnet-4-6"));
    }

    #[test]
    fn value_api_none_without_assistant_usage() {
        let tx = serde_json::json!({"messages": [{"role": "user", "content": "hi"}]});
        assert!(from_transcript_value(&tx).is_none());
    }

    // ── memoization ─────────────────────────────────────────────────────────
    //
    // `GET /sessions` re-derives usage for EVERY session, and the desktop polls
    // that list every 60s plus a four-fetch burst after each terminate. Without
    // a memo a daemon with ~10 hook-bound sessions re-read and fully re-parsed
    // tens of megabytes per poll, for data that had not changed.

    /// One assistant row, as it appears in a real transcript JSONL. Cost is
    /// deduped by message id, so distinct turns need distinct ids.
    fn jsonl_row(id: &str, output_tokens: u64) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "id": id,
                "model": "claude-opus-4-8",
                "usage": {
                    "input_tokens": 1000,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": 0,
                    "output_tokens": output_tokens
                }
            }
        })
        .to_string()
    }

    /// A temp path unique to this test binary + line, so tests don't collide.
    /// `read_at` only reads inside known transcript roots, so the fixture dir is
    /// registered as one — the same call a profile spawn makes for its own
    /// `CLAUDE_CONFIG_DIR`.
    fn temp_transcript(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("claudemon-usage-test-{tag}"));
        std::fs::create_dir_all(&dir).expect("temp dir");
        super::super::transcript::allow_root(&dir);
        dir.join("session.jsonl")
    }

    #[test]
    fn an_unchanged_transcript_is_not_re_parsed() {
        let path = temp_transcript("unchanged");
        // Both rows are the same length, so only the *content* differs — which
        // means a re-parse would be visible in the result while an unchanged
        // (len, mtime) stamp would not.
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).expect("write");
        let p = path.to_str().unwrap();

        let first = usage_for_path(Some(p));
        assert!(first.cost_usd > 0.0, "baseline usage was computed");

        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 999))).expect("rewrite");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(stamp)
            .expect("restore mtime");

        let second = usage_for_path(Some(p));
        assert_eq!(
            second.cost_usd, first.cost_usd,
            "same (len, mtime) => memo hit, no re-read"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_changed_transcript_is_re_parsed() {
        let path = temp_transcript("changed");
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).expect("write");
        let p = path.to_str().unwrap();
        let first = usage_for_path(Some(p));

        // Appending changes the length, so the stamp differs regardless of the
        // filesystem's mtime granularity.
        std::fs::write(
            &path,
            format!("{}\n{}\n", jsonl_row("m1", 500), jsonl_row("m2", 500)),
        )
        .expect("append");
        let second = usage_for_path(Some(p));
        assert!(
            second.cost_usd > first.cost_usd,
            "a grown transcript re-folds: {} then {}",
            first.cost_usd,
            second.cost_usd
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_truncated_transcript_is_re_parsed() {
        // A length-only check would miss a rewrite that shrinks the file.
        let path = temp_transcript("truncated");
        std::fs::write(
            &path,
            format!("{}\n{}\n", jsonl_row("m1", 500), jsonl_row("m2", 500)),
        )
        .expect("write");
        let p = path.to_str().unwrap();
        let first = usage_for_path(Some(p));

        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).expect("truncate");
        let second = usage_for_path(Some(p));
        assert!(
            second.cost_usd < first.cost_usd,
            "shrink invalidates the memo"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// The whole fold, from scratch, with no memo or saved state involved.
    fn folded_from_scratch(path: &std::path::Path) -> Usage {
        let key = path.to_str().unwrap();
        let mut fold = Fold::new(key);
        fold.advance(&usage_inputs(key));
        fold.usage()
    }

    fn forget(path: &std::path::Path) {
        USAGE_CACHE.lock().unwrap().remove(path.to_str().unwrap());
    }

    #[test]
    fn appended_lines_fold_onto_the_saved_state_exactly() {
        let path = temp_transcript("incremental");
        let sub_dir = path.with_extension("").join("subagents");
        let _ = std::fs::remove_dir_all(&sub_dir);
        let p = path.to_str().unwrap();
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).unwrap();
        usage_for_path(Some(p));

        // A row still being written (no newline yet) waits for its end.
        let half = jsonl_row("m2", 700);
        let (head, rest) = half.split_at(half.len() / 2);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        use std::io::Write;
        write!(file, "{head}").unwrap();
        let partial = usage_for_path(Some(p));
        assert_eq!(partial.cost_usd, folded_from_scratch(&path).cost_usd);
        writeln!(file, "{rest}").unwrap();
        // A replayed block of an already-billed message must stay deduped.
        writeln!(file, "{}", jsonl_row("m1", 500)).unwrap();
        // A sub-agent file appearing later folds from its start.
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(
            sub_dir.join("a.jsonl"),
            format!("{}\n", jsonl_row("s1", 300)),
        )
        .unwrap();

        let incremental = usage_for_path(Some(p));
        let scratch = folded_from_scratch(&path);
        assert!(incremental.cost_usd > partial.cost_usd);
        assert!((incremental.cost_usd - scratch.cost_usd).abs() < 1e-12);
        assert_eq!(incremental.context_tokens, scratch.context_tokens);
        assert_eq!(incremental.model, scratch.model);
        assert_eq!(incremental.context_limit, scratch.context_limit);
        assert_eq!(incremental.peak_context, scratch.peak_context);
        assert_eq!(incremental.last_request, scratch.last_request);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Through the file, which is not parsed whole.
    #[test]
    fn a_compaction_in_the_file_ends_the_last_request() {
        let path = temp_transcript("compacted");
        let p = path.to_str().unwrap();
        let at = |id: &str, time: &str| {
            let mut row: Value = serde_json::from_str(&jsonl_row(id, 500)).unwrap();
            row["timestamp"] = time.into();
            row
        };
        let summary = serde_json::json!({
            "type": "user", "isCompactSummary": true, "isSidechain": false,
            "timestamp": "2026-10-07T12:00:00.000Z",
            "message": {"role": "user", "content": "This session is being continued"}
        });
        std::fs::write(&path, "").unwrap();
        for (row, last) in [
            (at("m1", "2026-10-07T10:00:00.000Z"), Some("m1")),
            (summary, None),
            (at("m2", "2026-10-07T12:01:00.000Z"), Some("m2")),
        ] {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            writeln!(file, "{row}").unwrap();
            for usage in [usage_for_path(Some(p)), folded_from_scratch(&path)] {
                let id = usage.last_request.and_then(|request| request.message_id);
                assert_eq!(id.as_deref(), last, "{row}");
            }
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_transcript_rewritten_in_place_refolds_from_scratch() {
        let path = temp_transcript("rewritten");
        let p = path.to_str().unwrap();
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).unwrap();
        usage_for_path(Some(p));
        // Longer than before, so a length check alone would read only the
        // "new" bytes past the old cursor and keep m1's stale cost.
        std::fs::write(
            &path,
            format!("{}\n{}\n", jsonl_row("m1", 999), jsonl_row("m2", 1)),
        )
        .unwrap();
        let after = usage_for_path(Some(p));
        assert!((after.cost_usd - folded_from_scratch(&path).cost_usd).abs() < 1e-12);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_saved_fold_resumes_after_a_restart() {
        let path = temp_transcript("persisted");
        let p = path.to_str().unwrap();
        persist_usage_under(std::env::temp_dir().join("claudemon-usage-test-folds"));
        let saved = fold_file(p).unwrap();
        let _ = std::fs::remove_file(&saved);
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).unwrap();
        let first = usage_for_path(Some(p));
        assert!(saved.exists(), "the first fold of a session is saved");

        // A restart: nothing in memory, a line appended while it was down.
        forget(&path);
        PERSISTED.lock().unwrap().clear();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        use std::io::Write;
        writeln!(file, "{}", jsonl_row("m2", 500)).unwrap();
        let resumed = usage_for_path(Some(p));
        assert!(resumed.cost_usd > first.cost_usd);
        assert!((resumed.cost_usd - folded_from_scratch(&path).cost_usd).abs() < 1e-12);

        // One that counted differently is not trusted.
        let mut stale: Fold = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
        stale.long_prompt_tokens ^= 1;
        stale.billed.0[0].input *= 2;
        std::fs::write(&saved, serde_json::to_vec(&stale).unwrap()).unwrap();
        forget(&path);
        assert!((usage_for_path(Some(p)).cost_usd - resumed.cost_usd).abs() < 1e-12);
        let _ = std::fs::remove_file(&saved);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_deleted_sessions_usage_is_dropped_and_not_saved_again() {
        let path = temp_transcript("forgotten");
        let p = path.to_str().unwrap();
        persist_usage_under(std::env::temp_dir().join("claudemon-usage-test-folds"));
        let saved = fold_file(p).unwrap();
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).unwrap();
        let first = usage_for_path(Some(p));
        assert!(saved.exists());
        forget_usage(p).unwrap();
        assert!(!saved.exists());
        assert!(!USAGE_CACHE.lock().unwrap().contains_key(p));
        assert!(!PERSISTED.lock().unwrap().contains_key(p));

        // A listing that began before the delete still gets its answer.
        assert_eq!(usage_for_path(Some(p)).cost_usd, first.cost_usd);
        assert!(!saved.exists());
        let _ = std::fs::remove_file(&path);
    }

    /// A price change used to throw away every saved fold, so the first start
    /// after an update read every transcript again. A saved fold holds tokens
    /// and no dollars, and is priced on the way out.
    #[test]
    fn a_saved_fold_is_priced_when_it_is_read() {
        let path = temp_transcript("priced-on-read");
        let p = path.to_str().unwrap();
        persist_usage_under(std::env::temp_dir().join("claudemon-usage-test-folds"));
        let saved = fold_file(p).unwrap();
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).unwrap();
        forget(&path);
        let _ = std::fs::remove_file(&saved);
        let first = usage_for_path(Some(p));

        let mut on_disk: Value = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
        assert!(
            on_disk.get("pricing").is_none(),
            "a saved fold does not depend on the price table"
        );
        assert_eq!(
            on_disk["usage"]["cost_usd"], 0.0,
            "nor holds a priced total"
        );
        // The same tokens under a model that costs something else are the same
        // saved fold under another price table: the transcript is not read
        // again, and the new price is what shows.
        on_disk["billed"][0]["model"] = "claude-opus-4-1-20250805".into();
        std::fs::write(&saved, on_disk.to_string()).unwrap();
        forget(&path);
        let mut budget = 0;
        let repriced = fold_path(p, Some(&mut budget)).expect("nothing to read");
        assert!(first.cost_usd > 0.0);
        assert_ne!(repriced.cost_usd, first.cost_usd);
        let _ = std::fs::remove_file(&saved);
        let _ = std::fs::remove_file(&path);
    }

    /// The one model whose price depends on the prompt: long and short prompts
    /// are counted apart, so the ledger bills what turn-by-turn pricing would.
    #[test]
    fn long_and_short_prompts_are_billed_apart() {
        let over = super::super::pricing::LONG_PROMPT_TOKENS + 1;
        let t = tx(vec![
            assistant_msg("m1", "claude-haiku-5-5", 1_000, 0, 0, 1_000),
            assistant_msg("m2", "claude-haiku-5-5", over, 0, 0, 1_000),
            assistant_msg("m3", "claude-haiku-5-5", 1_000, 0, 0, 1_000),
        ]);
        let short = (1_000.0 * 0.10 + 1_000.0 * 0.50) / 1e6;
        let long = (over as f64 * 0.50 + 1_000.0 * 2.50) / 1e6;
        let cost = from_transcript(&t).unwrap().cost_usd;
        assert!((cost - (2.0 * short + long)).abs() < 1e-12, "{cost}");
    }

    /// Two asks for one session read its transcript once: the second waits for
    /// the first one's fold (or, on a budget, does not wait at all).
    #[test]
    fn a_second_ask_waits_for_the_fold_in_progress() {
        let path = temp_transcript("in-progress");
        let p = path.to_str().unwrap().to_owned();
        std::fs::write(&path, format!("{}\n", jsonl_row("m1", 500))).unwrap();
        let slot = Arc::new(Mutex::new(None));
        USAGE_CACHE.lock().unwrap().insert(p.clone(), slot.clone());
        let mut folding = slot.lock().unwrap();
        assert!(fold_path(&p, Some(&mut u64::MAX.clone())).is_none());
        let second = std::thread::spawn({
            let p = p.clone();
            move || usage_for_path(Some(&p))
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!second.is_finished());
        let mut fold = Fold::new(&p);
        fold.advance(&usage_inputs(&p));
        fold.billed.0[0].output = 1_000_000_000; // recognisably the first one's
        let expected = fold.usage().cost_usd;
        *folding = Some(fold);
        drop(folding);
        assert_eq!(second.join().unwrap().cost_usd, expected);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn old_folds_of_loaded_sessions_are_kept() {
        let dir = std::env::temp_dir().join(format!("claudemon-sweep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for key in ["/t/loaded.jsonl", "/t/gone.jsonl"] {
            std::fs::write(dir.join(fold_name(key)), "{}").unwrap();
        }
        let left = || std::fs::read_dir(&dir).unwrap().count();
        sweep_folds(&dir, std::iter::empty(), PERSIST_RETENTION);
        assert_eq!(left(), 2, "recent folds stay whoever they belong to");
        std::thread::sleep(std::time::Duration::from_millis(20));
        sweep_folds(
            &dir,
            ["/t/loaded.jsonl"].into_iter(),
            std::time::Duration::from_millis(1),
        );
        assert_eq!(left(), 1);
        assert!(dir.join(fold_name("/t/loaded.jsonl")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_transcript_stays_empty() {
        let usage = usage_for_path(Some("/nonexistent/does-not-exist.jsonl"));
        assert_eq!(usage.cost_usd, 0.0);
        assert_eq!(usage_for_path(None).cost_usd, 0.0);
    }
}
