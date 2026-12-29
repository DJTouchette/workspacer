//! `usage.report`, parsed into [`crate::usage::accounts::UsageReport`], and
//! `analytics.summary`, parsed into [`crate::usage::history::History`].
use serde_json::Value;

use crate::usage::accounts::{
    AccountProfile, ReportedAccount, ReportedWindow, UsageReport, UsedPercent, WINDOWS,
};
use crate::usage::history::{History, Slice, Spend};

/// A `usage.report` reply: `{evaluated_at, generated_at, providers: [{provider,
/// accounts: [{label, profiles, is_default, fresh, source, failure, windows:
/// {five_hour, seven_day, monthly}, model_windows: [...]}]}]}`. Anything missing reads as
/// empty, as the report's readers always have.
pub fn usage_report(report: &Value) -> UsageReport {
    let mut accounts = Vec::new();
    for provider in report["providers"].as_array().into_iter().flatten() {
        let id = provider["provider"].as_str().unwrap_or_default();
        for account in provider["accounts"].as_array().into_iter().flatten() {
            let windows = WINDOWS
                .iter()
                .filter(|(key, _)| !account["windows"][key].is_null())
                .map(|(key, label)| window(&account["windows"][key], (*label).into(), true))
                .collect();
            let model_windows = account["model_windows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|w| {
                    let name = w["name"].as_str().map(str::trim).unwrap_or_default();
                    window(w, name.into(), false)
                })
                .collect();
            accounts.push(ReportedAccount {
                provider: id.to_owned(),
                label: account["label"].as_str().unwrap_or_default().to_owned(),
                is_default: account["is_default"] == true,
                stale: account["fresh"] == false,
                transcript_bucket: account["source"] == "transcript"
                    || account["label"] == "unattributed",
                failure_kind: account["failure"]["kind"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                failure_detail: account["failure"]["detail"]
                    .as_str()
                    .filter(|d| !d.is_empty())
                    .map(|d| crate::conversation::presentation::head(d, 200)),
                windows,
                model_windows,
                profiles: account["profiles"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|profile| {
                        Some(AccountProfile {
                            id: profile["id"]
                                .as_str()
                                .filter(|id| !id.is_empty())?
                                .to_owned(),
                            name: profile["name"].as_str().unwrap_or_default().to_owned(),
                        })
                    })
                    .collect(),
            });
        }
    }
    UsageReport {
        evaluated_at: report["evaluated_at"]
            .as_i64()
            .or_else(|| report["generated_at"].as_i64()),
        accounts,
    }
}

fn window(w: &Value, label: String, paced: bool) -> ReportedWindow {
    let used = &w["used_percent"];
    let pace = &w["pace"];
    let known = paced
        && pace["known"] == true
        && matches!(
            pace["state"].as_str(),
            Some("on_track" | "ahead" | "overspending")
        );
    ReportedWindow {
        label,
        used: (!used.is_null()).then(|| UsedPercent {
            state: used["state"].as_str().unwrap_or_default().to_owned(),
            value: used["value"].as_f64(),
            reason: used["reason"].as_str().map(str::to_owned),
        }),
        resets_at: w["resets_at"].as_i64().filter(|r| *r > 0),
        current: w["is_current"] != false,
        pace: known.then(|| pace["state"].as_str().unwrap_or_default().to_owned()),
        expected_pct: known.then(|| pace["expectedPct"].as_f64()).flatten(),
    }
}

/// An `analytics.summary` reply: `{totals, byDay, byProject, byModel,
/// byProvider}`. A hub from before unpriced tokens were counted says nothing
/// of them; there, tokens that cost nothing had no price.
impl crate::requests::Reply for History {
    fn parse(reply: &Value) -> Option<Self> {
        let totals = reply.get("totals").filter(|v| v.is_object())?;
        let whole = |v: &Value| v.as_f64().filter(|n| *n >= 0.).unwrap_or(0.) as u64;
        let cost = |v: &Value| {
            v.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.)
                .unwrap_or(0.)
        };
        let slices = |name: &str| -> Vec<Slice> {
            let rows = reply[name].as_array().into_iter().flatten();
            rows.map(|row| {
                let (cost_usd, tokens) = (cost(&row["costUSD"]), whole(&row["tokens"]));
                Slice {
                    key: row["key"].as_str().unwrap_or_default().to_owned(),
                    spend: Spend {
                        sessions: whole(&row["sessions"]),
                        cost_usd,
                        tokens,
                        unpriced_tokens: match row.get("unpricedTokens") {
                            Some(unpriced) => whole(unpriced),
                            None if cost_usd == 0. => tokens,
                            None => 0,
                        },
                    },
                }
            })
            .collect()
        };
        let models = slices("byModel");
        Some(History {
            total: Spend {
                sessions: whole(&totals["sessions"]),
                cost_usd: cost(&totals["costUSD"]),
                tokens: whole(&totals["inputTokens"]) + whole(&totals["outputTokens"]),
                unpriced_tokens: match totals.get("unpricedTokens") {
                    Some(unpriced) => whole(unpriced),
                    None => models.iter().map(|m| m.spend.unpriced_tokens).sum(),
                },
            },
            unrecorded: whole(&totals["unrecordedSessions"]),
            days: slices("byDay"),
            projects: slices("byProject"),
            providers: slices("byProvider"),
            models,
        })
    }
}
