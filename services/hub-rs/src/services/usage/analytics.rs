//! Persistent headless history, separate from claudemon's owned state database.
//! Daemon reads use its embedded API; failed reads never become an empty fleet.
mod fold;
mod forget;
mod path;
mod store;
use crate::services::usage::pricing::Pricing;
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
/// A background pass re-folds a growing transcript at most this often (a fold
/// reads the whole file); explicit analytics queries always fold.
const REFOLD_EVERY: Duration = Duration::from_secs(30);
/// A background pass re-checks a recorded, ended session's files this often.
const ENDED_CHECK_EVERY: Duration = Duration::from_secs(300);
/// How much of the write-ahead log stays on disk once it is written back.
const WAL_KEPT: i64 = 8 * 1024 * 1024;
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}
fn n(values: &[&Value]) -> f64 {
    values
        .iter()
        .find_map(|v| v.as_f64().filter(|n| n.is_finite() && *n >= 0.))
        .unwrap_or(0.)
}
fn iso(value: &Value) -> String {
    let date = if let Some(s) = value.as_str() {
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|t| t.with_timezone(&chrono::Utc))
            .or_else(|| {
                chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .map(|d| d.and_utc())
            })
    } else {
        value
            .as_i64()
            .and_then(chrono::DateTime::from_timestamp_millis)
    };
    date.map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}
/// The record keys of a session's usage, and the columns they are kept in.
const USAGE: [(&str, &str); 4] = [
    ("inputTokens", "input_tokens"),
    ("outputTokens", "output_tokens"),
    ("costUSD", "cost_usd"),
    ("unpricedTokens", "unpriced_tokens"),
];
/// What an observation is for.
/// How long to wait for another process's lock on the store.
const BUSY: std::time::Duration = std::time::Duration::from_secs(5);
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// A client asks: fold whatever changed.
    Query,
    /// The watcher's periodic pass, which leaves out what it read just now.
    Background,
    /// The session is deleted next: nothing may be left for a later pass.
    Last,
}
pub struct Analytics {
    db: Mutex<Connection>,
    pricing: Arc<Pricing>,
    /// When each session's transcripts were last folded or checked.
    folded: Mutex<HashMap<String, Instant>>,
    /// Sessions whose transcripts could not be read, and why, so each reason
    /// is logged once rather than on every pass.
    unread: Mutex<HashMap<String, String>>,
}
impl Analytics {
    pub fn open(path: PathBuf, pricing: Arc<Pricing>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut db = Connection::open(path)?;
        db.busy_timeout(BUSY)?;
        // NORMAL is durable across crashes of this process under WAL; only a
        // power loss can drop the last commits, which the next pass rewrites.
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        // After a pass over many transcripts the log is far larger than it is
        // between passes; give that space back.
        db.pragma_update(None, "journal_size_limit", WAL_KEPT)?;
        // What a deleted session was called must not stay readable in the
        // pages it was removed from.
        db.pragma_update(None, "secure_delete", true)?;
        if !store::settled(&db)? {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            store::prepare(&tx)?;
            let rates = pricing.overrides();
            store::add_unpriced(&tx, |model| Pricing::prices(&rates, model))?;
            if store::has_retired(&tx)? {
                forget::after_an_older_hub(&tx)?;
            }
            tx.commit()?;
            // The store works without these; the next start tries again.
            if let Err(error) = store::settle(&db) {
                eprintln!("Analytics store could not be settled: {error:#}");
            }
            if store::has_retired(&db)?
                && let Err(error) = store::clean(&db)
            {
                eprintln!("Analytics store could not be compacted: {error:#}");
            }
            // Also what a failed one left in it, which can be all the space
            // the disk had.
            forget::empty_log(&db);
        }
        Ok(Self {
            db: Mutex::new(db),
            pricing,
            folded: Mutex::new(HashMap::new()),
            unread: Mutex::new(HashMap::new()),
        })
    }
    pub fn read(&self, method: &str, params: &Value) -> Result<Value> {
        store::read(
            &self.db.lock().unwrap(),
            method,
            params,
            chrono::Utc::now().timestamp_millis(),
        )
    }
    /// Record `snapshots`, then answer `method` from the store: every
    /// transcript whose files changed is folded again.
    pub fn observe_and_read(
        &self,
        method: &str,
        params: &Value,
        snapshots: &[Value],
        roots: &[PathBuf],
        now_ms: i64,
    ) -> Result<Value> {
        self.observe(method, params, snapshots, roots, now_ms, Reading::Query)
    }
    /// The watcher's periodic pass: as [`observe_and_read`](Self::observe_and_read),
    /// but a live transcript is re-folded at most every [`REFOLD_EVERY`] and a
    /// recorded, ended session is re-checked only every [`ENDED_CHECK_EVERY`].
    pub fn observe_in_background(
        &self,
        method: &str,
        params: &Value,
        snapshots: &[Value],
        roots: &[PathBuf],
        now_ms: i64,
    ) -> Result<Value> {
        self.observe(
            method,
            params,
            snapshots,
            roots,
            now_ms,
            Reading::Background,
        )
    }
    /// Record a stopped session for the last time, before it is deleted.
    /// Fails when what it used cannot be read now but may be later.
    pub fn count_last(&self, snapshot: &Value, roots: &[PathBuf], now_ms: i64) -> Result<()> {
        let snapshots = std::slice::from_ref(snapshot);
        let (method, params) = ("analytics.recent", json!({"limit": 1}));
        self.observe(method, &params, snapshots, roots, now_ms, Reading::Last)
            .map(drop)
    }
    /// Log why a session's transcripts are left out, once per reason.
    fn note_unread(&self, id: &str, error: &anyhow::Error) {
        let reason = format!("{error:#}");
        let mut unread = self.unread.lock().unwrap();
        if unread.get(id) != Some(&reason) {
            eprintln!("Analytics kept the recorded usage of session {id}: {reason}");
            unread.insert(id.to_owned(), reason);
        }
    }
    fn observe(
        &self,
        method: &str,
        params: &Value,
        snapshots: &[Value],
        roots: &[PathBuf],
        now_ms: i64,
        reading: Reading,
    ) -> Result<Value> {
        let background = reading == Reading::Background;
        let mut db = self.db.lock().unwrap();
        // Listing every project's transcripts is only needed for a session
        // whose snapshot does not name its own.
        let mut transcripts = None;
        let rates = self.pricing.overrides();
        let mut folded = self.folded.lock().unwrap();
        let within = |folded: &HashMap<String, Instant>, id: &str, window: Duration| {
            folded.get(id).is_some_and(|at| at.elapsed() < window)
        };
        // One transaction for the pass: a commit per session synced the disk
        // once per session ever recorded, every pass.
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for row in snapshots {
            let id = crate::services::sessions::row::SessionRow::new(row).id_str();
            if id.is_empty()
                || id.len() > 128
                || id.starts_with("agent-")
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                || !text(&row["hub"]).is_empty()
            {
                continue;
            }
            let prior = store::query(
                &tx,
                "SELECT * FROM session_history WHERE session_id=?",
                vec![id.to_string().into()],
            )?
            .pop()
            .unwrap_or(Value::Null);
            let provider = row["provider"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("claude");
            let updated = iso(row
                .get("updated_at")
                .or_else(|| row.get("lastActivity"))
                .unwrap_or(&Value::Null));
            // Asked under the write lock, for a pass read its rows before.
            if prior.is_null() && forget::is_gone(&tx, id, &updated)? {
                continue;
            }
            let counted_until = forget::counted_until(&tx, id, &row["copiedFrom"], &prior)?;
            let sl = row
                .get("statusLine")
                .or_else(|| row.get("status_line"))
                .unwrap_or(&Value::Null);
            let usage = &row["usage"];
            let model = [
                &usage["model"],
                &sl["modelDisplay"],
                &sl["model_display"],
                &sl["model"],
                &prior["model"],
            ]
            .into_iter()
            .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
            .unwrap_or("");
            let stopped = crate::services::sessions::row::SessionRow::new(row).ended();
            if background
                && stopped
                && crate::services::sessions::row::SessionRow::new(&prior).status_ended()
                && within(&folded, id, ENDED_CHECK_EVERY)
            {
                continue;
            }
            let started = iso(row
                .get("startedAt")
                .or_else(|| row.get("started_at"))
                .unwrap_or(&Value::Null));
            let start = if started.is_empty() {
                text(&prior["started_at"]).to_string()
            } else {
                started
            };
            let end = if stopped {
                if updated.is_empty() {
                    text(&prior["ended_at"]).to_string()
                } else {
                    updated
                }
            } else {
                String::new()
            };
            let workflows = row["workflows"].as_array().cloned().unwrap_or_default();
            let subagents = row["subagents"].as_array().map_or(0, Vec::len)
                + workflows
                    .iter()
                    .map(|w| w["agents"].as_array().map_or(0, Vec::len))
                    .sum::<usize>();
            let cwd = text(&row["cwd"]);
            let label = row["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| Path::new(cwd).file_name().and_then(|s| s.to_str()))
                .unwrap_or(&id[..id.len().min(8)]);
            let duration = chrono::DateTime::parse_from_rfc3339(&start)
                .ok()
                .map(|s| {
                    let finish = if stopped {
                        chrono::DateTime::parse_from_rfc3339(&end)
                            .map(|d| d.timestamp_millis())
                            .unwrap_or(s.timestamp_millis())
                    } else {
                        now_ms
                    };
                    (finish - s.timestamp_millis()).max(0)
                })
                .unwrap_or(0);
            let mut record = json!({"sessionId":id,"cwd":cwd,"agentName":label,"provider":provider,"model":model,"gitBranch":sl.get("gitBranch").or_else(||sl.get("git_branch")).unwrap_or(&prior["git_branch"]),"startedAt":start,"endedAt":end,"durationMs":duration,
    "inputTokens":n(&[&usage["totalInputTokens"],&sl["totalInputTokens"],&sl["total_input_tokens"],&prior["input_tokens"]]),"outputTokens":n(&[&usage["totalOutputTokens"],&sl["totalOutputTokens"],&sl["total_output_tokens"],&prior["output_tokens"]]),
    "costUSD":if provider=="claude"{n(&[&prior["cost_usd"],&usage["costUSD"],&usage["cost_usd"],&sl["costUSD"],&sl["cost_usd"]])}else{n(&[&sl["costUSD"],&sl["cost_usd"],&prior["cost_usd"]])},
    "peakContext":n(&[&row["peakContext"],&usage["contextTokens"],&usage["context_tokens"]]).max(n(&[&prior["peak_context"]])),"toolCalls":n(&[&row["totalToolCalls"],&row["tool_calls"],&prior["tool_calls"]]),"messageCount":n(&[&row["messageCount"],&prior["message_count"]]),"subagentCount":subagents,"workflowRuns":if workflows.is_empty(){n(&[&prior["workflow_runs"]])}else{workflows.len() as f64},"workflowFailed":workflows.iter().filter(|w|w["status"]=="failed").count(),"status":if stopped{"ended"}else{"active"},"updatedAt":iso(&now_ms.into())});
            if counted_until > 0 && provider != "claude" {
                let reported = [
                    n(&[
                        &usage["totalInputTokens"],
                        &sl["totalInputTokens"],
                        &sl["total_input_tokens"],
                    ]),
                    n(&[
                        &usage["totalOutputTokens"],
                        &sl["totalOutputTokens"],
                        &sl["total_output_tokens"],
                    ]),
                    n(&[&sl["costUSD"], &sl["cost_usd"]]),
                ];
                forget::leave_out_baseline(&tx, id, &prior, reported, &mut record)?;
            }
            record["unpricedTokens"] = unpriced(&prior, &record, sl).into();
            if counted_until > 0 && provider == "claude" {
                // Only its transcript says which usage is its own.
                for (to, from) in USAGE {
                    record[to] = n(&[&prior[from]]).into();
                }
            }
            let mut models = None;
            let mut fingerprint = None;
            let mut stamp_changed = false;
            if provider == "claude" {
                let candidate = row["transcriptPath"]
                    .as_str()
                    .or_else(|| row["transcript_path"].as_str())
                    .map(PathBuf::from)
                    .or_else(|| {
                        transcripts
                            .get_or_insert_with(|| index(roots))
                            .get(id)
                            .cloned()
                    });
                if let Some(candidate) = candidate {
                    let outcome = (|| -> Result<()> {
                        let files = fold::files(&candidate, roots)?;
                        let stamp = fold::fingerprint(&files)?;
                        let previous = store::query(
                            &tx,
                            "SELECT fingerprint FROM analytics_sources WHERE session_id=?",
                            vec![id.to_string().into()],
                        )?
                        .pop()
                        .unwrap_or(Value::Null);
                        let carry = |record: &mut Value| {
                            let others = [("model", "model"), ("peakContext", "peak_context")];
                            for (to, from) in USAGE.into_iter().chain(others) {
                                record[to] = prior[from].clone();
                            }
                        };
                        if previous["fingerprint"] != stamp
                            && background
                            && !stopped
                            && prior.is_object()
                            && within(&folded, id, REFOLD_EVERY)
                        {
                            // Still growing and folded moments ago: keep the
                            // last totals and leave the old stamp, so a
                            // later pass folds it.
                            carry(&mut record);
                            return Ok(());
                        }
                        folded.insert(id.to_string(), Instant::now());
                        // A price that arrived since is applied to the past.
                        let stale = previous["fingerprint"] != stamp
                            || n(&[&prior["unpriced_tokens"]]) > 0.
                                && store::unpriced_models(&tx, id)?
                                    .iter()
                                    .any(|model| Pricing::prices(&rates, model));
                        if stale {
                            stamp_changed = true;
                            if let Some(fold) = fold::recompute(&files, &rates, counted_until)? {
                                record["model"] = fold.model.into();
                                record["inputTokens"] = fold.input.into();
                                record["outputTokens"] = fold.output.into();
                                record["costUSD"] = fold.cost.into();
                                record["unpricedTokens"] = fold.unpriced.into();
                                record["peakContext"] = fold.peak.into();
                                models = Some(fold.models);
                            }
                        } else if prior.is_object() {
                            carry(&mut record);
                        }
                        fingerprint = Some(stamp);
                        Ok(())
                    })();
                    if let Err(error) = outcome {
                        if error.downcast_ref::<rusqlite::Error>().is_some() {
                            return Err(error);
                        }
                        // One session's unreadable transcripts (deleted, or
                        // under a Claude folder no profile names any more)
                        // cost that session its new usage, never the pass.
                        stamp_changed = false;
                        folded.insert(id.to_string(), Instant::now());
                        let deleted = error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                        if reading == Reading::Last && !deleted && error.is::<std::io::Error>() {
                            return Err(error.context("its transcript cannot be read"));
                        }
                        if !deleted {
                            self.note_unread(id, &error);
                        }
                        if prior.is_object() {
                            for (to, from) in USAGE {
                                record[to] = prior[from].clone();
                            }
                        } else if !deleted {
                            // Never recorded: an empty row would read as
                            // measured usage of nothing.
                            continue;
                        }
                    } else {
                        self.unread.lock().unwrap().remove(id);
                    }
                }
                // Claude's own total covers calls its transcript never
                // shows; it restarts at zero after a kill, so it only raises.
                // What it charged a model without a known price cannot be
                // told apart, so it says nothing of a session that used one.
                let own = n(&[&sl["costUSD"], &sl["cost_usd"]]);
                if counted_until == 0
                    && n(&[&record["unpricedTokens"]]) == 0.
                    && own > n(&[&record["costUSD"]])
                {
                    record["costUSD"] = own.into();
                }
            } else if !model.is_empty() {
                models = Some(split(store::models(&tx, id)?, model, &record));
            }
            // Rewriting an unchanged row every pass was most of this
            // service's disk traffic.
            if models.is_none() && !stamp_changed && store::unchanged(&prior, &record) {
                continue;
            }
            store::record(&tx, &record)?;
            if let Some(models) = models {
                tx.execute("DELETE FROM session_model_usage WHERE session_id=?", [id])?;
                for (model, slice) in models {
                    tx.execute("INSERT INTO session_model_usage(session_id,model,input_tokens,output_tokens,cost_usd,unpriced_tokens,updated_at) VALUES(?,?,?,?,?,?,?)",rusqlite::params![id,model,n(&[&slice["inputTokens"]]),n(&[&slice["outputTokens"]]),n(&[&slice["costUSD"]]),n(&[&slice["unpricedTokens"]]),text(&record["updatedAt"])])?;
                }
            }
            if let Some(stamp) = fingerprint {
                tx.execute(
                    "INSERT OR REPLACE INTO analytics_sources VALUES(?,?)",
                    rusqlite::params![id, stamp],
                )?;
            }
        }
        tx.commit()?;
        drop(folded);
        store::read(&db, method, params, now_ms)
    }
}
/// A session's usage by model, where only its running totals are known: what
/// came since the model changed is `model`'s, on top of the `known` split.
fn split(
    mut known: serde_json::Map<String, Value>,
    model: &str,
    record: &Value,
) -> serde_json::Map<String, Value> {
    const KEYS: [&str; 4] = ["inputTokens", "outputTokens", "costUSD", "unpricedTokens"];
    known.remove(model);
    if n(&[&record["unpricedTokens"]]) == 0. {
        for slice in known.values_mut() {
            slice["unpricedTokens"] = 0.into();
        }
    }
    let rest = KEYS.map(|key| {
        let others: f64 = known.values().map(|slice| n(&[&slice[key]])).sum();
        n(&[&record[key]]) - others
    });
    // Totals below what is known already are not a continuation of it.
    if rest.iter().any(|left| *left < -1e-9) {
        known.clear();
    }
    let mut own = json!({});
    for (key, left) in KEYS.iter().zip(rest) {
        own[*key] = if known.is_empty() {
            record[*key].clone()
        } else {
            left.max(0.).into()
        };
    }
    known.insert(model.to_string(), own);
    known
}
/// How many of a session's tokens its recorded cost leaves out, going by the
/// provider's own figure: all of them while it names no cost (a model with no
/// known price), and what came after once it stops naming one.
fn unpriced(prior: &Value, record: &Value, sl: &Value) -> f64 {
    let tokens = n(&[&record["inputTokens"]]) + n(&[&record["outputTokens"]]);
    if n(&[&record["costUSD"]]) == 0. {
        return tokens;
    }
    if n(&[&sl["costUSD"], &sl["cost_usd"]]) > 0. {
        return 0.;
    }
    let was = n(&[&prior["input_tokens"]]) + n(&[&prior["output_tokens"]]);
    (tokens - (was - n(&[&prior["unpriced_tokens"]]))).max(0.)
}
fn index(roots: &[PathBuf]) -> std::collections::BTreeMap<String, PathBuf> {
    let mut out = std::collections::BTreeMap::new();
    for root in roots {
        if let Ok(projects) = std::fs::read_dir(root) {
            for project in projects.flatten() {
                if !project.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                if let Ok(files) = std::fs::read_dir(project.path()) {
                    for file in files.flatten() {
                        let p = file.path();
                        if p.extension().is_some_and(|e| e == "jsonl")
                            && let Some(id) = p.file_stem().and_then(|s| s.to_str())
                        {
                            out.insert(id.into(), p);
                        }
                    }
                }
            }
        }
    }
    out
}

pub mod watcher;
pub use watcher::Watcher;
pub(crate) use watcher::install;
#[cfg(test)]
mod tests;
