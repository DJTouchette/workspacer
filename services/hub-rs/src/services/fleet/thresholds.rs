//! One-shot host observations. Cumulative usage never substitutes for a
//! correlated runtime context sample; epoch identity survives JSON precision.
use super::delivery;
use crate::services::sessions::row::SessionRow;
use crate::services::{fleet::progress::Deliver, fleet::task_store::OwnerLookup};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use workspacer_kernel::methods;

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("")
}
fn provider(value: &str) -> String {
    value.trim().to_lowercase()
}
fn ended(row: &Value) -> bool {
    SessionRow::new(row).over()
}
fn working(row: &Value) -> bool {
    matches!(
        text(row, "ambientState"),
        "thinking" | "streaming" | "background"
    )
}
/// What a blocked session is waiting for, when it is.
fn waiting_for(row: &Value) -> Option<&'static str> {
    match text(row, "ambientState") {
        "waiting_approval" => Some("an approval"),
        "waiting_input" => Some("an answer to its question"),
        _ => None,
    }
}
/// How long a block must last before it is reported, as for a parent's wake:
/// one answered at once is not worth a turn.
const BLOCK_SURVIVES_MS: i64 = 20_000;
fn unsupported(provider: &str) -> bool {
    matches!(provider, "opencode" | "pi")
}
fn pct(value: f64) -> String {
    format!("{:.1}", (value.clamp(0., 100.) * 10.).round() / 10.)
}
fn grouped(value: f64) -> String {
    let digits = (value as i64).to_string();
    let (sign, digits) = digits
        .strip_prefix('-')
        .map(|v| ("-", v))
        .unwrap_or(("", &digits));
    let mut result = sign.to_owned();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            result.push(',');
        }
        result.push(c);
    }
    result
}
#[derive(Clone, Debug)]
struct Health {
    used: f64,
    window: f64,
    percent: f64,
    observed: String,
    epoch: String,
    provider: String,
}
fn health(row: &Value, now: i64) -> Option<Health> {
    let raw = row.get("status_line").filter(|v| !v.is_null());
    let (sample, used, window, percent, source, observed) = if let Some(raw) = raw {
        (
            raw.get("context_health")?,
            "used_tokens",
            "window_tokens",
            "used_pct",
            "window_source",
            "observed_at",
        )
    } else {
        (
            row["statusLine"].get("contextHealth")?,
            "usedTokens",
            "windowTokens",
            "usedPct",
            "windowSource",
            "observedAt",
        )
    };
    let sample_provider = provider(text(sample, "provider"));
    let owner = provider(text(row, "provider"));
    let used = sample[used].as_f64()?;
    let window = sample[window].as_f64()?;
    let percent = sample[percent].as_f64()?;
    let epoch = if let Some(epoch) = sample["epoch"].as_str() {
        if epoch.starts_with('0')
            || epoch.is_empty()
            || !epoch.bytes().all(|c| c.is_ascii_digit())
            || epoch.parse::<u64>().ok()? == 0
        {
            return None;
        }
        epoch.to_owned()
    } else {
        let epoch = sample["epoch"].as_u64()?;
        if epoch == 0 || epoch > 9_007_199_254_740_991 {
            return None;
        }
        epoch.to_string()
    };
    let observed = text(sample, observed);
    let at = chrono::DateTime::parse_from_rfc3339(observed)
        .ok()?
        .timestamp_millis();
    if text(sample, source) != "runtime"
        || sample_provider.is_empty()
        || (!owner.is_empty() && sample_provider != owner)
        || window <= 0.
        || used < 0.
        || used > window
        || !percent.is_finite()
        || !(0. ..=100.).contains(&percent)
        || (used / window * 100. - percent).abs() > 0.01
        || at > now.saturating_add(5000)
        || now.saturating_sub(at) > 120_000
    {
        return None;
    }
    Some(Health {
        used,
        window,
        percent,
        observed: observed.into(),
        epoch,
        provider: sample_provider,
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Watch {
    pub id: String,
    pub session_id: String,
    pub watcher_session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_used_pct: Option<f64>,
    armed_at: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    context_provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_epoch: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    state: String,
    /// Moments to report (`finished`, `blocked`, `ended`), next to or instead
    /// of a threshold.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    on: Vec<String>,
    /// Sent messages when the watch was armed.
    #[serde(skip)]
    prompts: u64,
    /// The session has worked since the watch was armed, so going idle is a
    /// finish and not just a session that has not started.
    #[serde(skip)]
    worked: bool,
    #[serde(skip)]
    blocked_since: Option<i64>,
}
fn pick(row: &Value, raw: &str, camel: &str) -> f64 {
    row["status_line"][raw]
        .as_f64()
        .or_else(|| row["statusLine"][camel].as_f64())
        .unwrap_or(0.)
}
impl Watch {
    fn wants(&self, moment: &str) -> bool {
        self.on.iter().any(|on| on == moment)
    }
    /// The moment (`on`) the session has reached, if it is one asked for.
    fn moment(&mut self, row: &Value, now: i64) -> Option<String> {
        if self.on.is_empty() {
            return None;
        }
        self.worked |= working(row) || row["user_prompts"].as_u64().unwrap_or(0) > self.prompts;
        let Some(waiting) = waiting_for(row) else {
            self.blocked_since = None;
            // A session that is still starting has no state yet, and is not idle.
            let idle = text(row, "ambientState") == "idle";
            return (self.wants("finished") && self.worked && idle)
                .then(|| "finished its turn".to_owned());
        };
        // It got as far as asking, so what follows is a finish.
        self.worked = true;
        let since = *self.blocked_since.get_or_insert(now);
        (self.wants("blocked") && now.saturating_sub(since) >= BLOCK_SURVIVES_MS)
            .then(|| format!("waiting for {waiting}; arm another watch to hear when it finishes"))
    }
    /// What to say when the session is over and nothing is left to watch. Its
    /// parent already gets the finish wake, unless it asked for this moment.
    fn over(&self, row: Option<&Value>) -> Option<String> {
        let parent = row.map_or("", |row| text(row, "parentSessionId"));
        (!self.on.is_empty() || self.watcher_session_id != parent).then(|| {
            if row.is_some() {
                "ended; this watch is over".to_owned()
            } else {
                "gone from the hub; this watch is over".to_owned()
            }
        })
    }
    fn crossing(&mut self, row: &Value, now: i64) -> Option<String> {
        if let Some(threshold) = self.context_used_pct {
            let owner = provider(text(row, "provider"));
            let display = if owner.is_empty() { "unknown" } else { &owner };
            if !self.context_provider.is_empty()
                && !owner.is_empty()
                && owner != self.context_provider
            {
                return Some(format!(
                    "monitoring invalidated: contextUsedPct {}% watch crossed a provider/session boundary ({} → {display}); re-arm after a confirmed sample",
                    pct(threshold),
                    self.context_provider
                ));
            }
            if unsupported(&owner) {
                return Some(format!(
                    "monitoring invalidated: contextUsedPct {}% is unavailable for provider {display}; re-arm only on a provider with runtime context telemetry",
                    pct(threshold)
                ));
            }
            let h = health(row, now)?;
            if let Some(epoch) = &self.context_epoch
                && *epoch != h.epoch
            {
                return Some(format!(
                    "monitoring invalidated: contextUsedPct {}% watch crossed telemetry epoch {epoch} → {}; re-arm after the confirmed {} sample",
                    pct(threshold),
                    h.epoch,
                    h.provider
                ));
            }
            if self.context_provider.is_empty() {
                self.context_provider = h.provider.clone();
            }
            if self.context_epoch.is_none() {
                self.context_epoch = Some(h.epoch.clone());
            }
            return (h.percent>=threshold).then(||format!("contextUsedPct active context {}% ≥ {}% ({} / {} tokens; runtime-confirmed by {}; observed {}; epoch {})",pct(h.percent),pct(threshold),grouped(h.used),grouped(h.window),h.provider,h.observed,h.epoch));
        }
        if let Some(threshold) = self.tokens {
            let tokens = pick(row, "total_input_tokens", "totalInputTokens")
                + pick(row, "total_output_tokens", "totalOutputTokens");
            if tokens >= threshold {
                return Some(format!(
                    "tokens {} ≥ {}",
                    grouped(tokens),
                    grouped(threshold)
                ));
            }
        }
        if let Some(threshold) = self.usd {
            let cost = row["usage"]["costUSD"]
                .as_f64()
                .unwrap_or_else(|| pick(row, "cost_usd", "costUSD"));
            if cost >= threshold {
                return Some(format!("cost ${cost:.2} ≥ ${threshold:.2}"));
            }
        }
        if let Some(threshold) = self.idle_seconds {
            let last = row["lastActivity"]
                .as_i64()
                .filter(|v| *v > 0)
                .unwrap_or(now);
            let elapsed = now.saturating_sub(last) as f64 / 1000.;
            if elapsed >= threshold {
                let secs = elapsed.round() as i64;
                let threshold = threshold as i64;
                let state = text(row, "ambientState");
                return Some(if matches!(state, "" | "idle") {
                    format!("idle for {secs}s ≥ {threshold}s")
                } else {
                    format!("no activity for {secs}s ≥ {threshold}s (still reports {state})")
                });
            }
        }
        None
    }
}
/// `on`: which moments to report. Refused rather than guessed when unknown.
fn moments(value: &Value) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let refuse =
        || anyhow!("fleet.notifyWhen: on must be a list of \"finished\", \"blocked\" or \"ended\"");
    let mut on = Vec::new();
    for moment in value.as_array().ok_or_else(refuse)? {
        let moment = moment
            .as_str()
            .filter(|moment| matches!(*moment, "finished" | "blocked" | "ended"))
            .ok_or_else(refuse)?;
        if !on.iter().any(|known| known == moment) {
            on.push(moment.to_owned());
        }
    }
    Ok(on)
}
#[derive(Default)]
struct State {
    sequence: u64,
    watches: BTreeMap<String, Watch>,
    notices: Vec<Notice>,
}
/// A watch that fired, until its watcher has been told.
#[derive(Clone, Debug)]
struct Notice {
    watcher: String,
    entry: Value,
    /// When to (next) try, and how often it was refused.
    at: i64,
    refused: u32,
}
pub struct Thresholds {
    state: Mutex<State>,
    lookup: OwnerLookup,
    deliver: Deliver,
    stopped: tokio::sync::watch::Sender<bool>,
    replacements: Option<Arc<crate::services::fleet::manager_replacements::ReplacementState>>,
}
impl Thresholds {
    pub fn new(lookup: OwnerLookup, deliver: Deliver) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            lookup,
            deliver,
            stopped: tokio::sync::watch::channel(false).0,
            replacements: None,
        })
    }
    pub fn arm(&self, params: &Value, now: i64) -> Result<Value> {
        let id = text(params, "sessionId");
        if id.is_empty() {
            bail!("fleet.notifyWhen requires {{ sessionId }}");
        }
        let numeric = |name: &str| -> Result<Option<f64>> {
            let Some(value) = params.get(name).filter(|v| !v.is_null()) else {
                return Ok(None);
            };
            let value = value
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.)
                .ok_or_else(|| anyhow!("fleet.notifyWhen: {name} must be a positive number"))?;
            Ok(Some(value))
        };
        let tokens = numeric("tokens")?;
        let usd = numeric("usd")?;
        let idle_seconds = numeric("idleSeconds")?;
        let context_used_pct = numeric("contextUsedPct")?;
        if let Some(context) = context_used_pct {
            if context > 100. {
                bail!("fleet.notifyWhen: contextUsedPct must be a finite number in (0, 100]");
            }
            if tokens.is_some() || usd.is_some() || idle_seconds.is_some() {
                bail!(
                    "fleet.notifyWhen: contextUsedPct is a single-purpose health predicate and cannot be combined with tokens, usd, or idleSeconds"
                );
            }
        }
        let on = moments(&params["on"])?;
        if context_used_pct.is_some() && !on.is_empty() {
            bail!(
                "fleet.notifyWhen: contextUsedPct is a single-purpose health predicate and cannot be combined with on; arm two watches"
            );
        }
        if tokens.is_none()
            && usd.is_none()
            && idle_seconds.is_none()
            && context_used_pct.is_none()
            && on.is_empty()
        {
            bail!(
                "fleet.notifyWhen requires on (finished, blocked, ended) or at least one threshold: tokens, usd, idleSeconds, or contextUsedPct"
            );
        }
        let target =
            (self.lookup)(id).ok_or_else(|| anyhow!("fleet.notifyWhen: no such session {id}"))?;
        if ended(&target) {
            bail!("fleet.notifyWhen: session {id} has already ended — nothing left to watch");
        }
        let owner = provider(text(&target, "provider"));
        let h = health(&target, now);
        if context_used_pct.is_some() {
            if unsupported(&owner) {
                bail!(
                    "fleet.notifyWhen: contextUsedPct is unavailable for provider {owner}: it cannot emit a runtime context window"
                );
            }
            if !owner.is_empty()
                && !matches!(owner.as_str(), "claude" | "codex" | "copilot")
                && h.is_none()
            {
                bail!(
                    "fleet.notifyWhen: contextUsedPct cannot wait for unknown provider {owner} without a fresh runtime context sample"
                );
            }
        }
        let watcher = text(params, "notifySessionId");
        let watcher = if watcher.is_empty() {
            text(&target, "parentSessionId")
        } else {
            watcher
        };
        if watcher.is_empty() {
            bail!(
                "fleet.notifyWhen: no notifySessionId and the target has no parent session — pass your own session id as notifySessionId"
            );
        }
        if (self.lookup)(watcher).is_none_or(|row| ended(&row)) {
            bail!(
                "fleet.notifyWhen: notifySessionId {watcher} is not a live session — a watch with no recipient would fire into nothing"
            );
        }
        let mut state = self.state.lock().unwrap();
        if state
            .watches
            .values()
            .filter(|w| w.watcher_session_id == watcher)
            .count()
            >= 20
        {
            bail!(
                "fleet.notifyWhen: {watcher} already has 20 armed watches (max 20) — let some fire, or stop arming in a loop"
            );
        }
        state.sequence += 1;
        let mut watch = Watch {
            id: format!("w{}", state.sequence),
            session_id: id.into(),
            watcher_session_id: watcher.into(),
            tokens,
            usd,
            idle_seconds,
            context_used_pct,
            armed_at: now,
            context_provider: String::new(),
            context_epoch: None,
            state: String::new(),
            prompts: target["user_prompts"].as_u64().unwrap_or(0),
            worked: working(&target),
            blocked_since: None,
            on,
        };
        if !watch.on.is_empty() {
            // An idle session may have finished already: the caller has to
            // look, since this only reports the next finish.
            watch.state = if watch.worked {
                "working"
            } else if waiting_for(&target).is_some() {
                "blocked"
            } else {
                "idle"
            }
            .into();
        }
        if let Some(threshold) = context_used_pct {
            watch.context_provider = owner;
            if let Some(h) = h {
                watch.context_provider = h.provider;
                watch.context_epoch = Some(h.epoch);
                watch.state = if h.percent >= threshold {
                    "alreadySatisfied"
                } else {
                    "armed"
                }
                .into();
            } else {
                watch.state = "waitingForTelemetry".into();
            }
        }
        let result = serde_json::to_value(&watch)?;
        state.watches.insert(watch.id.clone(), watch);
        Ok(result)
    }
    /// Read every watch, then tell whoever is owed something.
    pub async fn sweep(&self, now: i64) {
        self.collect(now);
        for watcher in self.owed(now) {
            self.tell(&watcher, now).await;
        }
    }
    /// The watches that fired become notices to deliver.
    fn collect(&self, now: i64) {
        let mut guard = self.state.lock().unwrap();
        let State {
            watches, notices, ..
        } = &mut *guard;
        let gone = |id: &str| (self.lookup)(id).is_none_or(|row| ended(&row));
        notices.retain(|notice| !gone(&notice.watcher));
        watches.retain(|_, watch| {
            if gone(&watch.watcher_session_id) {
                return false;
            }
            let target = (self.lookup)(&watch.session_id);
            let crossed = match target.as_ref().filter(|row| !ended(row)) {
                Some(row) => watch
                    .moment(row, now)
                    .or_else(|| watch.crossing(row, now)),
                None => match watch.over(target.as_ref()) {
                    Some(over) => Some(over),
                    None => return false,
                },
            };
            let Some(crossed) = crossed else { return true };
            let label = target.as_ref().map_or_else(
                || "Agent".to_owned(),
                crate::services::fleet::progress::label,
            );
            let cwd = target
                .as_ref()
                .map_or(Value::Null, |row| row["cwd"].clone());
            notices.push(Notice {
                watcher: watch.watcher_session_id.clone(),
                entry: json!({"label":label,"sessionId":watch.session_id,"cwd":cwd,"crossed":crossed}),
                at: now,
                refused: 0,
            });
            false
        });
    }
    /// The sessions with a notice due.
    fn owed(&self, now: i64) -> BTreeSet<String> {
        let state = self.state.lock().unwrap();
        state
            .notices
            .iter()
            .filter(|notice| notice.at <= now)
            .map(|notice| notice.watcher.clone())
            .collect()
    }
    /// Deliver what `watcher` is owed as one message. A refusal keeps it for
    /// another try; one that may have arrived is not repeated.
    async fn tell(&self, watcher: &str, now: i64) {
        let mut due: Vec<Notice> = {
            let mut state = self.state.lock().unwrap();
            let (due, rest) = std::mem::take(&mut state.notices)
                .into_iter()
                .partition(|notice| notice.watcher == watcher && notice.at <= now);
            state.notices = rest;
            due
        };
        due.sort_by(|a, b| text(&a.entry, "sessionId").cmp(text(&b.entry, "sessionId")));
        let entries: Vec<_> = due.iter().map(|notice| notice.entry.clone()).collect();
        let Err(error) = self.send(watcher, &entries).await else {
            return;
        };
        eprintln!("a watch could not be reported to {watcher}: {error:#}");
        if !delivery::refused(&error) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        for mut notice in due {
            notice.refused += 1;
            if let Some(wait) = delivery::retry_after(notice.refused) {
                notice.at = now + wait;
                state.notices.push(notice);
            }
        }
    }
    async fn send(&self, watcher: &str, entries: &[Value]) -> Result<()> {
        let message = crate::services::fleet::fleet_messages::build("threshold", entries, false)?;
        let recipient = match &self.replacements {
            Some(state) => state.automatic_wake_target(watcher)?,
            None => watcher.to_owned(),
        };
        if let Some(state) = &self.replacements
            && state.hold_message(&recipient, &message, &[])?
        {
            return Ok(());
        }
        let _admission = self
            .replacements
            .as_ref()
            .map(|state| state.admit(&[&recipient]))
            .transpose()?;
        if (self.lookup)(&recipient).is_none_or(|row| ended(&row)) {
            bail!("{recipient} is over");
        }
        (self.deliver)(recipient, message).await
    }
    /// Whether any watch waits for a moment rather than a threshold.
    fn watching_moments(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.watches.values().any(|watch| !watch.on.is_empty())
    }
    pub fn close(&self) {
        self.stopped.send_replace(true);
    }
    pub async fn run(self: Arc<Self>, hub: crate::Handle) -> Result<()> {
        let mut stop = self.stopped.subscribe();
        if *stop.borrow() {
            return Ok(());
        }
        tokio::select! {r=hub.ready()=>{r?;},_=stop.changed()=>return Ok(())};
        // Thresholds are read every 15 seconds. A turn can start and end in
        // that time, so moments are read every 3 while one is awaited.
        let mut timer = tokio::time::interval(Duration::from_secs(3));
        let mut ticks = 0_u8;
        let mut deliveries = tokio::task::JoinSet::new();
        let mut telling = BTreeSet::new();
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        loop {
            tokio::select! {_=stop.changed()=>return Ok(()),_=timer.tick()=>{
            ticks=(ticks+1)%5;
            let now=chrono::Utc::now().timestamp_millis();
            if ticks==0||self.watching_moments(){self.collect(now);}
            // Bringing a paused watcher back takes a while: the others, and
            // the watches themselves, do not wait for it.
            for watcher in self.owed(now){
                if telling.insert(watcher.clone()){
                    let service=self.clone();
                    deliveries.spawn(async move{service.tell(&watcher,now).await;watcher});
                }
            }}
            Some(told)=deliveries.join_next()=>match told{
                Ok(watcher)=>{telling.remove(&watcher);}
                Err(error)=>{eprintln!("a watch report failed: {error}");if deliveries.is_empty(){telling.clear();}}
            }}
        }
    }
}

pub(crate) fn install(
    registrar: &mut crate::Registrar,
    services: &crate::services::Services,
) -> (
    Option<Arc<Thresholds>>,
    Option<tokio::task::JoinHandle<Result<()>>>,
) {
    let Some(delivery) = &services.fleet_delivery else {
        return (None, None);
    };
    let mut service = Thresholds::new(services.local_lookup(), delivery.messages());
    Arc::get_mut(&mut service).unwrap().replacements = services.replacements.clone();
    let hub = services.handle.clone();
    let handler = service.clone();
    registrar.handler(methods::FLEET_NOTIFY_WHEN, move |_, params| {
        let handler = handler.clone();
        async move { handler.arm(&params, chrono::Utc::now().timestamp_millis()) }
    });
    let running = service.clone();
    let task = tokio::spawn(async move { running.run(hub).await });
    (Some(service), Some(task))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_fleet_threshold_numbers_use_grouped_wire_text() {
        for (value, expected) in [
            (0.0, "0"),
            (999.0, "999"),
            (1000.0, "1,000"),
            (309412.0, "309,412"),
            (1234567.0, "1,234,567"),
        ] {
            assert_eq!(grouped(value), expected);
        }
    }
    /// The service, the session rows it reads, and the (target, text) sends.
    type Fixture = (
        Arc<Thresholds>,
        Arc<Mutex<BTreeMap<String, Value>>>,
        Arc<Mutex<Vec<(String, String)>>>,
    );
    fn fixture(fail: bool) -> Fixture {
        fixture_with(move |_| {
            if fail {
                Err(anyhow!("fixture rejected"))
            } else {
                Ok(())
            }
        })
    }
    /// As [`fixture`], with `answer` saying what becomes of the nth send.
    fn fixture_with(answer: impl Fn(usize) -> Result<()> + Send + Sync + 'static) -> Fixture {
        let answer = Arc::new(answer);
        let rows = Arc::new(Mutex::new(BTreeMap::from([
            (
                "worker".into(),
                json!({"sessionId":"worker","parentSessionId":"parent","provider":"codex","cwd":"/repo/leaf","ambientState":"streaming"}),
            ),
            (
                "parent".into(),
                json!({"sessionId":"parent","status":"idle"}),
            ),
        ])));
        let lookup = rows.clone();
        let sent = Arc::new(Mutex::new(Vec::new()));
        let deliveries = sent.clone();
        let service = Thresholds::new(
            Arc::new(move |id| lookup.lock().unwrap().get(id).cloned()),
            Arc::new(move |id, text| {
                let (deliveries, answer) = (deliveries.clone(), answer.clone());
                Box::pin(async move {
                    let mut deliveries = deliveries.lock().unwrap();
                    deliveries.push((id, text));
                    answer(deliveries.len())
                })
            }),
        );
        (service, rows, sent)
    }
    fn sample(epoch: Value) -> Value {
        json!({"provider":"codex","status_line":{"context_health":{"used_tokens":160,"window_tokens":200,"used_pct":80,"window_source":"runtime","observed_at":"2026-09-28T00:00:00Z","epoch":epoch,"provider":"codex"}}})
    }
    fn now() -> i64 {
        chrono::DateTime::parse_from_rfc3339("2026-09-28T00:00:00Z")
            .unwrap()
            .timestamp_millis()
    }
    #[test]
    fn correlated_context_requires_fresh_owner_exact_epoch_and_runtime_pair() {
        let now = now();
        let row = sample(json!("1788888888888888901"));
        let first = health(&row, now).unwrap();
        let second = health(&sample(json!("1788888888888888902")), now).unwrap();
        assert_ne!(first.epoch, second.epoch);
        for epoch in [
            json!(1788888888888888901_u64),
            json!(0),
            json!("01"),
            json!("+1"),
            json!("18446744073709551616"),
        ] {
            assert!(health(&sample(epoch), now).is_none());
        }
        assert!(health(&sample(json!(9007199254740991_u64)), now).is_some());
        assert!(health(&row, now + 120001).is_none());
        assert!(health(&row, now - 5001).is_none());
        for (key, value) in [
            ("window_source", json!("catalog")),
            ("used_pct", json!(81)),
            ("used_tokens", json!(201)),
            ("provider", json!("claude")),
        ] {
            let mut row = row.clone();
            row["status_line"]["context_health"][key] = value;
            assert!(health(&row, now).is_none());
        }
        let mut compat = json!({"provider":"codex","statusLine":{"contextHealth":{"usedTokens":160,"windowTokens":200,"usedPct":80,"windowSource":"runtime","observedAt":"2026-09-28T00:00:00Z","epoch":"1","provider":"codex"}}});
        assert!(health(&compat, now).is_some());
        compat["status_line"] = json!({});
        assert!(
            health(&compat, now).is_none(),
            "present raw block forbids stale compatibility fallback"
        );
    }
    #[tokio::test]
    async fn shared_context_contract_does_not_launder_cumulative_usage() {
        let corpus: Value = serde_json::from_str(include_str!(
            "../../../../../contracts/context-health-cases.json"
        ))
        .unwrap();
        for block in ["formatPctCases", "unsupportedProviders", "cumulativeCodex"] {
            assert!(corpus["vocabulary"]["blocks"][block]["loaders"].as_array().unwrap().iter().any(|loader|loader == "services/hub-rs/src/services/fleet/thresholds.rs::shared_context_contract_does_not_launder_cumulative_usage"),"Rust watch consumer missing from {block} contract");
        }
        assert_eq!(corpus["formatPctCases"].as_array().unwrap().len(), 10);
        for case in corpus["formatPctCases"].as_array().unwrap() {
            assert_eq!(
                pct(case["input"].as_f64().unwrap()),
                case["expected"].as_str().unwrap()
            );
        }
        let (service, rows, sent) = fixture(false);
        assert!(
            !corpus["unsupportedProviders"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        for case in corpus["unsupportedProviders"].as_array().unwrap() {
            let owner = case["provider"].as_str().unwrap();
            assert!(!owner.trim().is_empty());
            rows.lock().unwrap().get_mut("worker").unwrap()["provider"] = case["provider"].clone();
            let error = service
                .arm(&json!({"sessionId":"worker","contextUsedPct":80}), now())
                .unwrap_err();
            assert!(error.to_string().contains(&format!(
                "contextUsedPct is unavailable for provider {owner}"
            )));
            assert!(service.state.lock().unwrap().watches.is_empty());
        }
        assert_eq!(corpus["cumulativeCodex"].as_array().unwrap().len(), 1);
        let case = &corpus["cumulativeCodex"][0];
        let percent =
            case["inputTokens"].as_f64().unwrap() / case["windowTokens"].as_f64().unwrap() * 100.0;
        assert!(
            percent > case["thresholdPct"].as_f64().unwrap(),
            "fixture no longer kills cumulative-token fallback"
        );
        {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["provider"] = json!("codex");
            worker["status_line"] = json!({"total_input_tokens":case["inputTokens"],"total_output_tokens":case["outputTokens"],"context_window_size":case["windowTokens"]});
        }
        assert_eq!(
            service
                .arm(
                    &json!({"sessionId":"worker","contextUsedPct":case["thresholdPct"]}),
                    now()
                )
                .unwrap()["state"],
            "waitingForTelemetry"
        );
        service.sweep(now()).await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(service.state.lock().unwrap().watches.len(), 1);
        let mut successor = sample(json!("1788888888888888902"))["status_line"].clone();
        successor["context_health"]["used_tokens"] = case["inputTokens"].clone();
        successor["context_health"]["window_tokens"] = case["windowTokens"].clone();
        successor["context_health"]["used_pct"] = json!(percent);
        rows.lock().unwrap().get_mut("worker").unwrap()["status_line"] = successor;
        service.sweep(now()).await;
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(
            sent.lock().unwrap()[0]
                .1
                .contains("runtime-confirmed by codex")
        );
        assert!(service.state.lock().unwrap().watches.is_empty());
    }
    #[tokio::test]
    async fn idle_streaming_raw_usage_and_one_shot_failure_coalesce() {
        let (service, rows, sent) = fixture(true);
        {
            let mut rows = rows.lock().unwrap();
            let worker = rows.get_mut("worker").unwrap();
            worker["lastActivity"] = json!(1000);
            worker["status_line"] =
                json!({"total_input_tokens":1001,"total_output_tokens":9,"cost_usd":2});
            worker["statusLine"] = json!({"totalInputTokens":1,"costUSD":0});
        }
        for params in [
            json!({"tokens":1000,"usd":1}),
            json!({"idleSeconds":10}),
            json!({"usd":1}),
        ] {
            let mut p = params;
            p["sessionId"] = json!("worker");
            service.arm(&p, 1000).unwrap();
        }
        service.sweep(12000).await;
        service.sweep(14000).await;
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "parent");
        assert!(sent[0].1.contains("tokens 1,010 ≥ 1,000"));
        assert!(
            sent[0]
                .1
                .contains("no activity for 11s ≥ 10s (still reports streaming)")
        );
        assert!(sent[0].1.contains("cost $2.00 ≥ $1.00"));
    }
    #[tokio::test]
    async fn lifetime_limits_and_dead_recipients_do_not_invent_deliveries() {
        let (service, rows, sent) = fixture(false);
        for params in [
            json!({}),
            json!({"tokens":0}),
            json!({"tokens":"1"}),
            json!({"contextUsedPct":101}),
            json!({"contextUsedPct":80,"usd":1}),
        ] {
            let mut p = params;
            p["sessionId"] = json!("worker");
            assert!(service.arm(&p, now()).is_err());
        }
        for _ in 0..20 {
            service
                .arm(&json!({"sessionId":"worker","tokens":1}), now())
                .unwrap();
        }
        assert!(
            service
                .arm(&json!({"sessionId":"worker","tokens":1}), now())
                .is_err()
        );
        rows.lock().unwrap().get_mut("parent").unwrap()["status"] = json!("ended");
        service.sweep(now()).await;
        assert!(sent.lock().unwrap().is_empty());
        assert!(service.state.lock().unwrap().watches.is_empty());
    }
    /// Arm `on`, put the worker through `states` (ambient state, status,
    /// milliseconds since arming) and return what was sent.
    async fn moments_of(on: Value, start: &str, states: &[(&str, &str, i64)]) -> Vec<String> {
        let (service, rows, sent) = fixture(false);
        let set = |state: &str, status: &str| {
            let mut rows = rows.lock().unwrap();
            let row = rows.get_mut("worker").unwrap();
            row["ambientState"] = json!(state);
            row["status"] = json!(status);
        };
        set(start, "active");
        service
            .arm(&json!({"sessionId":"worker","on":on}), now())
            .unwrap();
        for (state, status, at) in states {
            set(state, status);
            service.sweep(now() + at).await;
        }
        let sent = sent.lock().unwrap();
        sent.iter().map(|(_, text)| text.clone()).collect()
    }
    #[tokio::test]
    async fn moments_fire_once_for_a_finish_a_lasting_block_or_the_end() {
        let all = || json!(["finished", "blocked", "ended"]);
        let (idle, work) = (("idle", "active", 1000), ("streaming", "active", 2000));
        let one = |sent: Vec<String>, what: &str| {
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].contains(what), "{sent:?}");
        };
        // Idle before it has worked is not a finish, and a finish is told once.
        assert!(moments_of(all(), "idle", &[idle]).await.is_empty());
        one(
            moments_of(all(), "idle", &[idle, work, idle, work, idle]).await,
            "finished its turn",
        );
        one(
            moments_of(all(), "streaming", &[idle]).await,
            "finished its turn",
        );
        assert!(
            moments_of(all(), "streaming", &[("", "active", 1000)])
                .await
                .is_empty()
        );
        // A block answered within 20 seconds is not told; a lasting one is.
        let ask = |at| ("waiting_approval", "active", at);
        assert!(
            moments_of(all(), "streaming", &[ask(0), work, ask(21_000)])
                .await
                .is_empty()
        );
        one(
            moments_of(all(), "streaming", &[ask(0), ask(20_000)]).await,
            "waiting for an approval",
        );
        // Only what was asked for, but the end always.
        assert!(
            moments_of(json!(["blocked"]), "streaming", &[idle])
                .await
                .is_empty()
        );
        one(
            moments_of(json!(["blocked"]), "streaming", &[("idle", "ended", 1000)]).await,
            "ended",
        );
    }
    #[tokio::test]
    async fn a_session_paused_for_idleness_is_neither_over_nor_deaf() {
        for paused in ["worker", "parent"] {
            let (service, rows, sent) = fixture(false);
            service
                .arm(&json!({"sessionId":"worker","on":["finished"]}), now())
                .unwrap();
            {
                let mut rows = rows.lock().unwrap();
                rows.get_mut("worker").unwrap()["ambientState"] = json!("idle");
                let row = rows.get_mut(paused).unwrap();
                row["status"] = json!("ended");
                row["mode"] = json!("stopped");
                row["stop_reason"] = json!("idle");
            }
            service.sweep(now()).await;
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), 1, "{paused}");
            assert!(sent[0].1.contains("finished its turn"), "{paused}");
        }
    }
    #[tokio::test]
    async fn a_refused_report_is_repeated_and_one_that_may_have_arrived_is_not() {
        use crate::services::fleet::progress::UncertainDelivery;
        for (uncertain, sends) in [(false, 2), (true, 1)] {
            let (service, rows, sent) = fixture_with(move |nth| match (nth, uncertain) {
                (1, false) => Err(anyhow!("refused")),
                (1, true) => Err(UncertainDelivery("timed out".into()).into()),
                _ => Ok(()),
            });
            service
                .arm(&json!({"sessionId":"worker","on":["finished"]}), now())
                .unwrap();
            rows.lock().unwrap().get_mut("worker").unwrap()["ambientState"] = json!("idle");
            for at in [0, 1000, 5000, 600_000] {
                service.sweep(now() + at).await;
            }
            let sent = sent.lock().unwrap();
            assert_eq!(sent.len(), sends, "{sent:?}");
            assert!(sent.iter().all(|one| *one == sent[0]));
        }
    }
    #[tokio::test]
    async fn a_short_turn_between_two_sweeps_is_a_finish() {
        let (service, rows, sent) = fixture(false);
        rows.lock().unwrap().get_mut("worker").unwrap()["ambientState"] = json!("idle");
        let armed = service.arm(&json!({"sessionId":"worker","on":["finished"]}), now());
        assert_eq!(armed.unwrap()["state"], "idle");
        rows.lock().unwrap().get_mut("worker").unwrap()["user_prompts"] = json!(1);
        service.sweep(now()).await;
        assert_eq!(sent.lock().unwrap().len(), 1);
    }
    #[tokio::test]
    async fn a_watch_on_a_session_that_ends_is_reported_unless_its_parent_is_told_anyway() {
        for (watcher, gone, told) in [
            ("parent", false, 0),
            ("other", false, 1),
            ("other", true, 1),
        ] {
            let (service, rows, sent) = fixture(false);
            rows.lock()
                .unwrap()
                .insert("other".into(), json!({"sessionId":"other","status":"idle"}));
            service
                .arm(
                    &json!({"sessionId":"worker","tokens":9,"notifySessionId":watcher}),
                    now(),
                )
                .unwrap();
            if gone {
                rows.lock().unwrap().remove("worker");
            } else {
                rows.lock().unwrap().get_mut("worker").unwrap()["status"] = json!("ended");
            }
            service.sweep(now()).await;
            assert_eq!(sent.lock().unwrap().len(), told, "{watcher} gone={gone}");
            assert!(service.state.lock().unwrap().watches.is_empty());
        }
    }
    #[test]
    fn unknown_moments_and_a_mix_with_context_health_are_refused() {
        let (service, _, _) = fixture(false);
        for bad in [
            json!({"sessionId":"worker","on":["done"]}),
            json!({"sessionId":"worker","on":"finished"}),
            json!({"sessionId":"worker","on":[]}),
            json!({"sessionId":"worker","on":["finished"],"contextUsedPct":80}),
        ] {
            assert!(service.arm(&bad, now()).is_err(), "{bad}");
        }
    }
    #[tokio::test]
    async fn epoch_transition_invalidates_instead_of_silently_rebinding() {
        let (service, rows, sent) = fixture(false);
        rows.lock().unwrap().get_mut("worker").unwrap()["status_line"] =
            sample(json!("1788888888888888901"))["status_line"].clone();
        assert_eq!(
            service
                .arm(&json!({"sessionId":"worker","contextUsedPct":90}), now())
                .unwrap()["state"],
            "armed"
        );
        rows.lock().unwrap().get_mut("worker").unwrap()["status_line"] =
            sample(json!("1788888888888888902"))["status_line"].clone();
        service.sweep(now()).await;
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0]
                .1
                .contains("1788888888888888901 → 1788888888888888902")
        );
        assert!(sent[0].1.contains("monitoring invalidated"));
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn arm_responses_are_detached_from_live_sweep_state() {
        let (service, rows, _) = fixture(false);
        let response = service
            .arm(&json!({"sessionId":"worker","contextUsedPct":90}), now())
            .unwrap();
        let before = response.clone();
        rows.lock().unwrap().get_mut("worker").unwrap()["status_line"] =
            sample(json!("1788888888888888901"))["status_line"].clone();
        service.sweep(now()).await;
        let live = service.state.lock().unwrap().watches[response["id"].as_str().unwrap()].clone();
        assert_eq!(live.context_epoch.as_deref(), Some("1788888888888888901"));
        assert!(response.get("contextEpoch").is_none());
        assert_eq!(response, before);
        // Exercise the public arm/sweep paths concurrently, not merely cloning
        // a fixture object: each returned JSON object owns its entire payload.
        for _ in 0..64 {
            let (service, rows, _) = fixture(false);
            let running = service.clone();
            let sweep = tokio::spawn(async move {
                for _ in 0..16 {
                    rows.lock().unwrap().get_mut("worker").unwrap()["status_line"] =
                        sample(json!("1788888888888888901"))["status_line"].clone();
                    running.sweep(now()).await;
                    tokio::task::yield_now().await;
                }
            });
            let response = service
                .arm(&json!({"sessionId":"worker","contextUsedPct":90}), now())
                .unwrap();
            let encoded = serde_json::to_vec(&response).unwrap();
            sweep.await.unwrap();
            assert_eq!(serde_json::to_vec(&response).unwrap(), encoded);
            assert!(response["id"].as_str().is_some_and(|id| !id.is_empty()));
        }
    }
}
