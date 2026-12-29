//! Account usage windows from the hub's `usage.report`: every provider, every
//! account, with no live session. Unavailable windows and windows that rolled
//! over are skipped, and a percentage is shown only when it was measured for
//! the window open now. A login whose windows should have a reading but do not
//! (expired sign-in, failed poll, not polled yet) stays listed with that state
//! instead of silently vanishing; only providers that publish no windows at
//! all (and the hub's "unattributed" transcript bucket) are left out.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    /// "5h", "Week" or "Month"; a per-model weekly window carries the
    /// provider's name for the model ("Fable").
    pub label: String,
    pub pct: f64,
    pub resets_at: Option<i64>,
    /// Hub pacing verdict when known: "on_track", "ahead" or "overspending".
    pub pace: Option<String>,
    pub expected_pct: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    /// "claude", "codex", …
    pub provider: String,
    /// "Claude" for the default login, "Claude · work" for a profile.
    pub title: String,
    pub stale: bool,
    /// Why the last refresh failed, when it did; the reading may still stand.
    pub failure: Option<String>,
    pub windows: Vec<Window>,
    /// Set when no window has a current reading: a short state ("Sign in
    /// again", "Refresh failed", "No reading yet") and the hub's reason.
    pub unmeasured: Option<Unmeasured>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Unmeasured {
    pub state: &'static str,
    pub reason: String,
    /// A failure the user can act on, rather than a reading still to come.
    pub error: bool,
}

impl Account {
    /// The window to show when there is room for one: the shortest, which
    /// is the one that blocks soonest (5h, else weekly, else monthly).
    pub fn primary(&self) -> Option<&Window> {
        self.windows.first()
    }
}

/// A `usage.report` as read (see [`crate::wire::dto::usage`]): every
/// provider's accounts and their windows, before the clock decides which
/// windows are current. [`UsageReport::accounts`] makes the readings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageReport {
    /// When the hub evaluated the report (epoch seconds).
    pub evaluated_at: Option<i64>,
    pub accounts: Vec<ReportedAccount>,
}

/// One account of one provider, as the report lists it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReportedAccount {
    /// "claude", "codex", …
    pub provider: String,
    pub label: String,
    pub is_default: bool,
    /// The hub marked the reading not fresh.
    pub stale: bool,
    /// The hub's transcript bucket (sessions whose login is not known): not
    /// an account, and never listed.
    pub transcript_bucket: bool,
    /// The last refresh failure's kind (`needs_reauth`, …), or empty.
    pub failure_kind: String,
    /// Its detail, shortened, when there is one.
    pub failure_detail: Option<String>,
    /// The account's own windows that the report carries, in [`WINDOWS`]
    /// order (5h, weekly, monthly).
    pub windows: Vec<ReportedWindow>,
    /// Weekly windows the plan meters per model.
    pub model_windows: Vec<ReportedWindow>,
    /// The launch profiles that sign in to this account (Claude only; none
    /// from a hub too old to say).
    pub profiles: Vec<AccountProfile>,
}

/// A launch profile, as a [`ReportedAccount`] names it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccountProfile {
    pub id: String,
    pub name: String,
}

/// Another signed-in Claude account a session could go on with.
#[derive(Clone, Debug, PartialEq)]
pub struct OtherAccount {
    pub profile: AccountProfile,
    /// "5-hour 58% left · weekly 24% left", or that it is not known.
    pub left: String,
    /// One of its own windows is used up as well.
    pub spent: bool,
}

/// One window of a [`ReportedAccount`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReportedWindow {
    /// "5h", "Week" or "Month"; the model's name for a per-model window.
    pub label: String,
    /// `used_percent`, when the window carries one.
    pub used: Option<UsedPercent>,
    pub resets_at: Option<i64>,
    /// False when the hub says the window is not the one open now.
    pub current: bool,
    /// Hub pacing verdict when known: "on_track", "ahead" or "overspending".
    pub pace: Option<String>,
    pub expected_pct: Option<f64>,
}

/// A window's `used_percent`: `ok` with a value, `unknown` with a reason,
/// or `unavailable`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsedPercent {
    pub state: String,
    pub value: Option<f64>,
    pub reason: Option<String>,
}

impl ReportedWindow {
    /// The measured percentage, if this window is open at `now` and has one.
    /// A percentage without a reset cannot be placed in the current window,
    /// so it is history, not a reading.
    fn reading(&self, now: i64) -> Option<f64> {
        if !self.current || self.resets_at.is_some_and(|r| r <= now) {
            return None;
        }
        let used = self.used.as_ref()?;
        self.resets_at
            .and(used.value)
            .filter(|_| used.state == "ok")
            .filter(|p| p.is_finite() && (0. ..=100.).contains(p))
    }

    fn unavailable(&self) -> bool {
        self.used.as_ref().is_some_and(|u| u.state == "unavailable")
    }
}

/// "just now", "45s ago", "3m ago".
pub fn ago(at: i64, now: i64) -> String {
    match (now - at).max(0) {
        s if s < 10 => "just now".into(),
        s if s < 60 => format!("{s}s ago"),
        s if s < 3_600 => format!("{}m ago", s / 60),
        s => format!("{}h ago", s / 3_600),
    }
}

/// The account-wide windows a report carries: wire key and label.
pub const WINDOWS: [(&str, &str); 3] = [
    ("five_hour", "5h"),
    ("seven_day", "Week"),
    ("monthly", "Month"),
];

fn provider_name(provider: &str) -> String {
    match crate::kernel::Provider::known(provider) {
        Some(known) => known.label().into(),
        None => {
            let other = provider;
            let mut chars = other.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        }
    }
}

impl UsageReport {
    /// Each listed account's readings at `now` (epoch seconds).
    pub fn accounts(&self, now: i64) -> Vec<Account> {
        self.accounts
            .iter()
            .filter_map(|account| account.reading(now))
            .collect()
    }

    /// The signed-in Claude accounts besides the one launch profile `current`
    /// signs in to (the default login when empty), most left first. Empty
    /// when the report does not say which account that is. `model` is the
    /// session's: a plan may meter it on its own too.
    pub fn other_claude_accounts(&self, current: &str, model: &str, now: i64) -> Vec<OtherAccount> {
        let model = model.to_lowercase();
        // As the kernel's `Window::spent`: a capped account may read 99.5.
        let spent = |pct: f64| pct >= 99.5;
        let mine = |account: &&ReportedAccount| {
            if current.is_empty() {
                account.is_default
            } else {
                account.profiles.iter().any(|profile| profile.id == current)
            }
        };
        let claude = || self.accounts.iter().filter(|a| a.provider == "claude");
        if !claude().any(|account| mine(&account)) {
            return Vec::new();
        }
        let mut others: Vec<(f64, OtherAccount)> = claude()
            .filter(|account| !mine(account))
            .filter(|account| {
                !matches!(
                    account.failure_kind.as_str(),
                    "needs_reauth" | "no_credentials"
                )
            })
            .filter_map(|account| {
                let profile = account.profiles.first()?.clone();
                let mut read: Vec<(String, f64, Option<i64>)> = account
                    .windows
                    .iter()
                    .filter_map(|w| Some((w.label.as_str(), w.reading(now)?, w.resets_at)))
                    // Extra usage is money, not what is left of the plan.
                    .filter_map(|(label, pct, resets_at)| match label {
                        "5h" => Some(("5-hour".into(), pct, resets_at)),
                        "Week" => Some(("weekly".into(), pct, resets_at)),
                        _ => None,
                    })
                    .collect();
                read.extend(
                    account
                        .model_windows
                        .iter()
                        .filter(|w| !w.label.is_empty() && model.contains(&w.label.to_lowercase()))
                        .filter_map(|w| {
                            Some((format!("{} weekly", w.label), w.reading(now)?, w.resets_at))
                        }),
                );
                let words = |(label, pct, resets_at): &(String, f64, Option<i64>)| match resets_at
                    .filter(|_| spent(*pct))
                {
                    Some(at) => format!("{label} used up, resets in {}", resets_in(at, now)),
                    None => format!("{label} {}% left", (100. - pct).floor() as u64),
                };
                let most = read.iter().map(|(_, pct, _)| *pct).fold(0., f64::max);
                let left = match read.as_slice() {
                    [] => "what is left is not known".to_owned(),
                    read => read.iter().map(words).collect::<Vec<_>>().join(" · "),
                };
                // One not read yet goes after those known to have some left.
                let order = if read.is_empty() { 99.4 } else { most };
                let spent = spent(most);
                let other = OtherAccount {
                    profile,
                    left,
                    spent,
                };
                Some((order, other))
            })
            .collect();
        others.sort_by(|a, b| a.0.total_cmp(&b.0));
        others.into_iter().map(|(_, other)| other).collect()
    }
}

impl ReportedAccount {
    fn reading(&self, now: i64) -> Option<Account> {
        let mut windows = Vec::new();
        for w in &self.windows {
            if w.unavailable() {
                continue;
            }
            let Some(pct) = w.reading(now) else {
                continue;
            };
            windows.push(Window {
                label: w.label.clone(),
                pct,
                resets_at: w.resets_at,
                pace: w.pace.clone(),
                expected_pct: w.expected_pct,
            });
        }
        // Weekly windows the plan meters per model, after the account's own.
        for w in &self.model_windows {
            if w.label.is_empty() {
                continue;
            }
            let Some(pct) = w.reading(now) else {
                continue;
            };
            windows.push(Window {
                label: crate::conversation::presentation::head(&w.label, 24),
                pct,
                resets_at: w.resets_at,
                pace: None,
                expected_pct: None,
            });
        }
        // The transcript bucket aggregates sessions whose login is not
        // known; it is not an account and has no windows of its own.
        if self.transcript_bucket {
            return None;
        }
        let failure_detail = self.failure_detail.clone();
        let unmeasured = if windows.is_empty() {
            let states = self
                .windows
                .iter()
                .filter_map(|w| w.used.as_ref())
                .collect::<Vec<_>>();
            // Every window structurally unavailable (a plan with no
            // limits, a provider that publishes none) and nothing failed:
            // there is no usage to show, so the account is left out.
            if failure_detail.is_none() && states.iter().all(|w| w.state == "unavailable") {
                return None;
            }
            let reason = failure_detail.clone().unwrap_or_else(|| {
                states
                    .iter()
                    .find(|w| w.state != "unavailable")
                    .and_then(|w| w.reason.as_deref())
                    .map(|r| crate::conversation::presentation::head(r, 200))
                    .unwrap_or_else(|| "The hub has no current reading for this account.".into())
            });
            let reauth = self.failure_kind == "needs_reauth"
                || reason.to_lowercase().starts_with("needsreauth");
            Some(if reauth {
                Unmeasured {
                    state: "Sign in again",
                    reason,
                    error: true,
                }
            } else if failure_detail.is_some() {
                Unmeasured {
                    state: "Refresh failed",
                    reason,
                    error: true,
                }
            } else {
                Unmeasured {
                    state: "No reading yet",
                    reason,
                    error: false,
                }
            })
        } else {
            None
        };
        let label = self.label.as_str();
        let title = if self.is_default || label.is_empty() || label == "default" {
            provider_name(&self.provider)
        } else {
            format!("{} · {label}", provider_name(&self.provider))
        };
        Some(Account {
            provider: self.provider.clone(),
            title,
            stale: self.stale,
            failure: failure_detail,
            windows,
            unmeasured,
        })
    }
}

/// "2h 14m", "3d 4h", "12m" until `resets_at`.
pub fn resets_in(resets_at: i64, now: i64) -> String {
    let secs = (resets_at - now).max(0);
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    match (days, hours) {
        (0, 0) => format!("{}m", minutes.max(1)),
        (0, h) => format!("{h}h {minutes}m"),
        (d, h) => format!("{d}d {h}h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::dto::usage::usage_report;
    use serde_json::json;

    /// Per-model weekly windows follow the account's own, named by model; one
    /// that rolled over or has no reading is left out like any other window.
    #[test]
    fn per_model_weekly_windows_follow_the_account_windows() {
        let now = 1_000_000;
        let ok = |pct: f64, reset: i64| json!({"used_percent":{"state":"ok","value":pct},"resets_at":reset,"is_current":true});
        let model = |name: &str, pct: f64, reset: i64| {
            let mut w = ok(pct, reset);
            w["name"] = name.into();
            w
        };
        let report = json!({"providers":[{"provider":"claude","accounts":[
            {"label":"default","is_default":true,"fresh":true,
             "windows":{"five_hour": ok(42.0, now + 3600), "seven_day": ok(18.0, now + 86_400)},
             "model_windows":[
                model("Fable", 61.5, now + 86_400),
                model("Opus", 9.0, now - 5),
                {"name":"Sonnet","used_percent":{"state":"unknown","reason":"x"},"resets_at":now + 60}
             ]}
        ]}]});
        let accounts = usage_report(&report).accounts(now);
        let labels: Vec<_> = accounts[0]
            .windows
            .iter()
            .map(|w| w.label.as_str())
            .collect();
        assert_eq!(labels, ["5h", "Week", "Fable"]);
        assert_eq!(accounts[0].windows[2].pct, 61.5);
        assert_eq!(accounts[0].primary().map(|w| w.label.as_str()), Some("5h"));
    }

    #[test]
    fn a_session_can_go_on_with_the_other_signed_in_accounts() {
        let now = 1_000_000;
        let ok = |pct: f64| json!({"used_percent":{"state":"ok","value":pct},"resets_at":now+7_200,"is_current":true});
        let account = |id: &str, five: f64, week: f64| {
            json!({"account":id,"label":id,"is_default":id == "default",
                "model_windows":[{"name":"Opus","used_percent":{"state":"ok","value":99.6},
                    "resets_at":now+7_200,"is_current":true}],
                "profiles":[{"id":id,"name":id.to_uppercase()}],
                "windows":{"five_hour":ok(five),"seven_day":ok(week),"monthly":ok(100.)}})
        };
        let mut expired = account("old", 1., 1.);
        expired["failure"] = json!({"kind":"needs_reauth","detail":"x"});
        let mut unread = account("new", 0., 0.);
        unread["windows"] = json!({});
        let mut unnamed = account("folder", 0., 0.);
        unnamed["profiles"] = json!([]);
        let report = usage_report(&json!({"providers":[
            {"provider":"claude","accounts":[account("default", 100., 40.), account("spent", 20., 100.),
                unread, account("work", 41.5, 76.), expired, unnamed]},
            {"provider":"codex","accounts":[account("cx", 0., 0.)]}]}));
        let others = |current: &str| {
            let named = |o: OtherAccount| (o.profile.name, o.left, o.spent);
            let others = report.other_claude_accounts(current, "claude-sonnet-5-6", now);
            others.into_iter().map(named).collect::<Vec<_>>()
        };
        let from_default = others("default");
        assert_eq!(
            from_default,
            [
                (
                    "WORK".into(),
                    "5-hour 58% left · weekly 24% left".into(),
                    false
                ),
                ("NEW".into(), "what is left is not known".into(), false),
                (
                    "SPENT".into(),
                    "5-hour 80% left · weekly used up, resets in 2h 0m".into(),
                    true
                ),
            ]
        );
        assert_eq!(others(""), from_default, "none recorded: the default login");
        let opus = report.other_claude_accounts("default", "claude-opus-5-6", now);
        assert!(opus.iter().all(|account| account.spent), "for this model");
        let work = opus.iter().find(|o| o.profile.id == "work").unwrap();
        assert_eq!(
            work.left,
            "5-hour 58% left · weekly 24% left · Opus weekly used up, resets in 2h 0m"
        );
        assert_eq!(others("work")[1].0, "DEFAULT");
        assert!(
            others("gone").is_empty(),
            "whose account that is, is not known"
        );
    }

    #[test]
    fn accounts_keep_only_current_measured_windows() {
        let now = 1_000_000;
        let ok = |pct: f64, reset: i64| json!({"used_percent":{"state":"ok","value":pct},"resets_at":reset,"is_current":true});
        let report = json!({"providers":[
            {"provider":"claude","accounts":[
                {"label":"default","is_default":true,"fresh":true,"windows":{
                    "five_hour": {"used_percent":{"state":"ok","value":42.0},"resets_at":now+3600,
                        "pace":{"known":true,"state":"on_track","expectedPct":40.0}},
                    "seven_day": ok(18.0, now + 86_400),
                    "monthly": {"used_percent":{"state":"unavailable","reason":"no extra usage"}}
                }},
                {"label":"work","is_default":false,"fresh":false,"windows":{
                    "five_hour": ok(90.0, now - 10),
                    "seven_day": {"used_percent":{"state":"ok","value":5.0},"resets_at":null},
                    "monthly": ok(61.0, now + 10)
                }},
                {"label":"empty","windows":{"five_hour":{"used_percent":{"state":"unknown","reason":"expired"}}}}
            ]},
            {"provider":"codex","accounts":[{"label":"","windows":{"five_hour": ok(7.0, now + 60)}}]}
        ]});
        let accounts = usage_report(&report).accounts(now);
        assert_eq!(accounts.len(), 4);
        assert_eq!(accounts[0].title, "Claude");
        assert_eq!(accounts[0].windows.len(), 2);
        assert_eq!(accounts[0].windows[0].pace.as_deref(), Some("on_track"));
        assert_eq!(accounts[0].windows[0].expected_pct, Some(40.));
        assert_eq!(accounts[0].unmeasured, None);
        // A rolled-over window and a reset-less reading are dropped.
        assert_eq!(accounts[1].title, "Claude · work");
        assert!(accounts[1].stale);
        assert_eq!(accounts[1].windows.len(), 1);
        assert_eq!(accounts[1].windows[0].label, "Month");
        // An account with no current reading stays listed, explained.
        assert_eq!(accounts[2].title, "Claude · empty");
        assert!(accounts[2].primary().is_none());
        let state = accounts[2].unmeasured.as_ref().unwrap();
        assert_eq!((state.state, state.error), ("No reading yet", false));
        assert_eq!(state.reason, "expired");
        assert_eq!(accounts[3].title, "Codex");
        assert_eq!(accounts[0].primary().unwrap().label, "5h");
        assert_eq!(
            accounts[1].primary().unwrap().label,
            "Month",
            "the shortest window present"
        );
    }

    /// The shape claudemon reported on 2026-10-04 when the sidebar showed
    /// only Codex: a Claude login needing sign-in, the transcript bucket, a
    /// Codex plan with only a weekly window, and Copilot without any windows.
    #[test]
    fn unmeasured_logins_are_explicit_and_unmetered_ones_are_left_out() {
        let now = 1_000_000;
        let reauth = json!({"used_percent":{"state":"unknown","reason":"NeedsReauth: oauth token expired"},"resets_at":null});
        let none = |why: &str| json!({"used_percent":{"state":"unavailable","reason":why},"resets_at":null});
        let report = json!({"providers":[
            {"provider":"claude","accounts":[
                {"account":"","label":"default","is_default":true,"source":"oauth_poll","fresh":null,"failure":null,"windows":{
                    "five_hour":{"used_percent":{"state":"unknown","reason":"not polled yet"},"resets_at":null},
                    "seven_day":{"used_percent":{"state":"unknown","reason":"not polled yet"},"resets_at":null},
                    "monthly":none("extra usage is not enabled")}},
                {"account":"/home/u/.claude/accounts/work","label":"work","is_default":false,"source":"oauth_poll",
                    "failure":{"kind":"needs_reauth","detail":"oauth token expired","at":now - 60},
                    "windows":{"five_hour":reauth,"seven_day":reauth,"monthly":reauth}},
                {"account":null,"label":"unattributed","is_default":false,"source":"transcript","failure":null,
                    "windows":{"five_hour":{"used_percent":{"state":"unknown","reason":"no account"}}}}
            ]},
            {"provider":"codex","accounts":[{"label":"pro","is_default":true,"source":"disk","failure":null,"windows":{
                "five_hour":none("plan publishes no five-hour window"),
                "seven_day":{"used_percent":{"state":"ok","value":9.0},"resets_at":now + 86_400,"is_current":true},
                "monthly":none("Codex publishes no monthly window")}}]},
            {"provider":"copilot","accounts":[{"label":"copilot","is_default":true,"source":"disk","failure":null,"windows":{
                "five_hour":none("no quota record"),"seven_day":none("no quota record"),"monthly":none("no quota record")}}]}
        ]});
        let accounts = usage_report(&report).accounts(now);
        let titles: Vec<_> = accounts.iter().map(|a| a.title.as_str()).collect();
        assert_eq!(titles, ["Claude", "Claude · work", "Codex"]);
        let claude = accounts[0].unmeasured.as_ref().unwrap();
        assert_eq!((claude.state, claude.error), ("No reading yet", false));
        assert_eq!(claude.reason, "not polled yet");
        let work = accounts[1].unmeasured.as_ref().unwrap();
        assert_eq!((work.state, work.error), ("Sign in again", true));
        assert_eq!(work.reason, "oauth token expired");
        assert_eq!(accounts[2].primary().unwrap().label, "Week");
        assert_eq!(accounts[2].unmeasured, None);
    }

    #[test]
    fn freshness_reads_naturally() {
        assert_eq!(ago(100, 105), "just now");
        assert_eq!(ago(100, 145), "45s ago");
        assert_eq!(ago(100, 100 + 180), "3m ago");
        assert_eq!(
            usage_report(&json!({"evaluated_at":7,"generated_at":3})).evaluated_at,
            Some(7)
        );
        assert_eq!(
            usage_report(&json!({"generated_at":3})).evaluated_at,
            Some(3)
        );
    }

    #[test]
    fn reset_countdowns_read_naturally() {
        assert_eq!(resets_in(100, 100), "1m");
        assert_eq!(resets_in(100 + 8_040, 100), "2h 14m");
        assert_eq!(resets_in(100 + 3 * 86_400 + 4 * 3_600, 100), "3d 4h");
    }

    #[test]
    fn antigravity_windows_and_secondary_model_group_render_under_antigravity() {
        let now = 1_000_000;
        let report = json!({"providers":[
            {"provider":"antigravity","accounts":[{
                "label":"default","is_default":true,"source":"oauth_poll","fresh":true,"failure":null,
                "windows":{
                    "five_hour":{"used_percent":{"state":"ok","value":27.1},"resets_at":now + 3600,"is_current":true},
                    "seven_day":{"used_percent":{"state":"ok","value":6.8},"resets_at":now + 86_400,"is_current":true},
                    "monthly":{"used_percent":{"state":"unavailable","reason":"Antigravity does not meter a monthly overage window"}}
                },
                "model_windows":[
                    {"name":"Claude & GPT","used_percent":{"state":"ok","value":12.0},"resets_at":now + 86_400,"is_current":true}
                ]
            }]}
        ]});
        let accounts = usage_report(&report).accounts(now);
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].title, "Antigravity");
        assert_eq!(accounts[0].provider, "antigravity");
        let labels: Vec<_> = accounts[0]
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.pct))
            .collect();
        assert_eq!(
            labels,
            [("5h", 27.1), ("Week", 6.8), ("Claude & GPT", 12.0)]
        );
    }
}
