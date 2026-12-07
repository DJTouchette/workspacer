//! The Claude account-usage cache: the latest rate-limit reading (and the
//! latest poll failure) per Claude config root, patched into each Claude
//! session's status line at ingest.

use super::*;

/// The Claude account-usage cache, keyed by Claude config root (`""` = the
/// daemon's default root). Owned by [`SessionStore`].
#[derive(Clone, Default)]
pub(super) struct AccountUsageCache {
    /// Latest account-level rate-limit reading from the CLI's usage reply
    /// (see `session::account_usage`), keyed by Claude config root (`""` = the
    /// daemon's default). One entry per logged-in account: a profile spawn
    /// with its own `CLAUDE_CONFIG_DIR` is a different login with different
    /// usage windows, and a single global copy used to stamp the default account's
    /// gauges onto its sessions. Patched into each Claude session's status
    /// line at ingest time from ITS root's entry — the stream transport's
    /// `rate_limit_event` rarely carries `utilization`, so without this a
    /// stream session never shows a usage percentage.
    pub(super) readings: Arc<std::sync::RwLock<std::collections::HashMap<String, AccountUsage>>>,
    /// Why a root's last poll FAILED, keyed the same way. Kept beside the
    /// readings rather than folded into them because the two answer different
    /// questions and a consumer needs both: a root can have a stale reading
    /// AND a current failure, and "we asked and were refused" is not the same
    /// answer as "we never asked". Without this, a failed poll was silent, and
    /// silence at the surface is indistinguishable from 0% — which reads as
    /// "plenty of headroom" and is the one thing the gauge must never lie
    /// about. Cleared on the next success.
    pub(super) errors:
        Arc<std::sync::RwLock<std::collections::HashMap<String, AccountUsageFailure>>>,
    /// Latest Antigravity CLI (`/usage`) quota reading, shared across all
    /// Antigravity sessions on this host.
    pub(super) antigravity_reading: Arc<std::sync::RwLock<Option<AccountUsage>>>,
    /// Why the last Antigravity `/usage` poll failed, if it did. Cleared on
    /// the next success.
    pub(super) antigravity_error: Arc<std::sync::RwLock<Option<AccountUsageFailure>>>,
    /// The models each Claude login may run, as its CLI lists them (see
    /// `session::claude_models`), keyed by config root like the readings.
    pub(super) claude_models: Arc<
        std::sync::RwLock<
            std::collections::HashMap<String, crate::session::claude_models::ClaudeModels>,
        >,
    >,
}

/// A classified account-usage poll failure, with when it happened. `kind` is
/// what a surface must branch on: `NeedsReauth` is actionable, `NoCredentials`
/// means this account was never a source, `Unreachable` is transient. None of
/// them is zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountUsageFailure {
    pub kind: UsageFailure,
    pub detail: String,
    pub at: OffsetDateTime,
}

impl SessionStore {
    /// The model list last read from `root`'s CLI, fresh or not.
    pub fn claude_models_for(
        &self,
        root: &str,
    ) -> Option<crate::session::claude_models::ClaudeModels> {
        let root = crate::session::account_usage::normalize_root(root);
        self.account_usage
            .claude_models
            .read()
            .unwrap()
            .get(&root)
            .cloned()
    }

    /// Backdate `root`'s model list (tests of staleness).
    #[cfg(test)]
    pub(crate) fn age_claude_models(&self, root: &str, by: time::Duration) {
        let root = crate::session::account_usage::normalize_root(root);
        if let Some(entry) = self
            .account_usage
            .claude_models
            .write()
            .unwrap()
            .get_mut(&root)
        {
            entry.fetched_at -= by;
        }
    }

    /// Record what `root`'s CLI just listed: a probe's answer, or a stream
    /// session's own `initialize` reply.
    pub fn set_claude_models(&self, root: &str, models: Vec<serde_json::Value>) {
        let root = crate::session::account_usage::normalize_root(root);
        self.account_usage.claude_models.write().unwrap().insert(
            root,
            crate::session::claude_models::ClaudeModels {
                models,
                fetched_at: OffsetDateTime::now_utc(),
            },
        );
    }

    /// Overlay the account-level rate-limit reading for one config root onto a
    /// status line. A fresh account reading wins field-wise over whatever the
    /// session's own wire delivered: usage windows are account-scoped so it
    /// can't disagree except by being newer, and the stream wire's rare
    /// `utilization` (it only rides warning events) would otherwise go stale
    /// and stick. The root MUST be the session's own (`claude_config_root`) —
    /// a different root is a different login whose usage windows are unrelated.
    /// Absent / stale readings leave the line untouched.
    pub(super) fn patch_rate_limits(&self, status: &mut StatusLine, root: &str) {
        let guard = self.account_usage.readings.read().unwrap();
        let Some(u) = guard.get(root) else { return };
        if !u.is_fresh(OffsetDateTime::now_utc()) {
            return;
        }
        let mut injected = false;
        let mut fill = |dst: &mut Option<f64>, src: Option<f64>| {
            if src.is_some() {
                *dst = src;
                injected = true;
            }
        };
        fill(&mut status.five_hour_pct, u.five_hour_pct);
        fill(&mut status.seven_day_pct, u.seven_day_pct);
        fill(&mut status.monthly_pct, u.monthly_pct);
        // Resets: the wire reliably carries these even when it omits the
        // percent, so only fill gaps — never replace a present value.
        if status.five_hour_resets_at.is_none() {
            status.five_hour_resets_at = u.five_hour_resets_at;
        }
        if status.seven_day_resets_at.is_none() {
            status.seven_day_resets_at = u.seven_day_resets_at;
        }
        if status.monthly_resets_at.is_none() {
            status.monthly_resets_at = u.monthly_resets_at;
        }
        // Usage-window lengths: this reading is Claude's, whose usage windows
        // are named by
        // their length. Stamp each one that actually has a reading, so clients
        // can label "5 hours" / "7 days" instead of just "5h"/"7d". The monthly
        // overage usage window has no fixed length, so it stays unreported.
        if status.five_hour_window_minutes.is_none()
            && (status.five_hour_pct.is_some() || status.five_hour_resets_at.is_some())
        {
            status.five_hour_window_minutes = Some(CLAUDE_FIVE_HOUR_WINDOW_MINUTES);
        }
        if status.seven_day_window_minutes.is_none()
            && (status.seven_day_pct.is_some() || status.seven_day_resets_at.is_some())
        {
            status.seven_day_window_minutes = Some(CLAUDE_SEVEN_DAY_WINDOW_MINUTES);
        }
        if status.overage_out_of_credits.is_none() {
            status.overage_out_of_credits = u.out_of_credits;
        }
        if injected && status.received_at.is_none() {
            status.received_at = Some(OffsetDateTime::now_utc());
        }
    }

    /// Store a new account-level usage reading for one config root and push
    /// the patched status line to that root's live Claude sessions — and ONLY
    /// that root's: other roots are other logins whose gauges this reading
    /// says nothing about. Deliberately does NOT bump `updated_at` — a
    /// background poll is not session activity.
    pub fn set_account_usage(&self, root: &str, usage: AccountUsage) {
        self.account_usage
            .readings
            .write()
            .unwrap()
            .insert(root.to_string(), usage);
        // A success retires the last failure: keeping it would leave a root
        // permanently flagged needs-reauth after the CLI rotated its token.
        self.account_usage.errors.write().unwrap().remove(root);
        let targets: Vec<(String, Option<String>, StatusLine)> = self
            .states
            .iter()
            .filter(|e| {
                e.provider.is_claude()
                    && e.mode != SessionMode::Stopped
                    && e.claude_config_root() == root
            })
            .map(|e| {
                (
                    e.key().clone(),
                    e.cwd.clone(),
                    e.status_line.clone().unwrap_or_default(),
                )
            })
            .collect();
        for (session_id, cwd, mut status_line) in targets {
            self.patch_rate_limits(&mut status_line, root);
            if let Some(mut entry) = self.states.get_mut(&session_id) {
                entry.status_line = Some(status_line.clone());
            }
            let _ = self.status_tx.send(StatusLineUpdate {
                session_id,
                cwd,
                status_line,
            });
        }
    }

    /// Snapshot of the latest usage reading for one config root (`""` = the
    /// default account), if any. May be stale — callers gate on
    /// [`AccountUsage::is_fresh`] themselves.
    pub fn account_usage_for(&self, root: &str) -> Option<AccountUsage> {
        self.account_usage
            .readings
            .read()
            .unwrap()
            .get(root)
            .cloned()
    }

    /// Record a classified poll failure for one config root. Deliberately does
    /// NOT drop the previous reading: a stale-but-real number plus "and the
    /// last refresh failed because the token expired" is strictly more
    /// information than either alone, and dropping the reading would make an
    /// expired account look like a brand-new one.
    pub fn set_account_usage_error(&self, root: &str, err: UsageError) {
        self.account_usage.errors.write().unwrap().insert(
            root.to_string(),
            AccountUsageFailure {
                kind: err.kind,
                detail: err.detail,
                at: OffsetDateTime::now_utc(),
            },
        );
    }

    /// The last recorded failure for one config root, if the most recent poll
    /// did not succeed.
    pub fn account_usage_error_for(&self, root: &str) -> Option<AccountUsageFailure> {
        self.account_usage.errors.read().unwrap().get(root).cloned()
    }

    /// Every config root the store has an opinion about — a reading, a
    /// failure, or both. Union, sorted, deduped.
    pub fn known_account_roots(&self) -> Vec<String> {
        let mut roots: Vec<String> = self
            .account_usage
            .readings
            .read()
            .unwrap()
            .keys()
            .cloned()
            .chain(self.account_usage.errors.read().unwrap().keys().cloned())
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    /// Whether any non-stopped Claude session exists — the account-usage
    /// poller's gate, so the daemon never polls the endpoint while idle.
    pub fn has_live_claude_session(&self) -> bool {
        self.states
            .iter()
            .any(|e| e.provider.is_claude() && e.mode != SessionMode::Stopped)
    }

    /// Distinct Claude config roots among live Claude sessions (`""` = the
    /// daemon's default) — one poll target per logged-in account. Empty while
    /// idle, which is what keeps the poller quiet.
    pub fn live_claude_config_roots(&self) -> Vec<String> {
        let mut roots: Vec<String> = self
            .states
            .iter()
            .filter(|e| e.provider.is_claude() && e.mode != SessionMode::Stopped)
            .map(|e| e.claude_config_root())
            .collect();
        roots.sort();
        roots.dedup();
        roots
    }

    /// Overlay the fresh Antigravity `/usage` reading onto an Antigravity
    /// session's status line (5h and weekly quota windows).
    pub(super) fn patch_antigravity_rate_limits(&self, status: &mut StatusLine) {
        let guard = self.account_usage.antigravity_reading.read().unwrap();
        let Some(u) = guard.as_ref() else { return };
        if !u.is_fresh(OffsetDateTime::now_utc()) {
            return;
        }
        let mut injected = false;
        if let Some(pct) = u.five_hour_pct {
            status.five_hour_pct = Some(pct);
            injected = true;
        }
        if let Some(pct) = u.seven_day_pct {
            status.seven_day_pct = Some(pct);
            injected = true;
        }
        if u.five_hour_resets_at.is_some() {
            status.five_hour_resets_at = u.five_hour_resets_at;
        }
        if u.seven_day_resets_at.is_some() {
            status.seven_day_resets_at = u.seven_day_resets_at;
        }
        if status.five_hour_pct.is_some() || status.five_hour_resets_at.is_some() {
            status.five_hour_window_minutes =
                Some(crate::providers::antigravity_usage::FIVE_HOUR_MINUTES);
        }
        if status.seven_day_pct.is_some() || status.seven_day_resets_at.is_some() {
            status.seven_day_window_minutes =
                Some(crate::providers::antigravity_usage::SEVEN_DAY_MINUTES);
        }
        if injected && status.received_at.is_none() {
            status.received_at = Some(OffsetDateTime::now_utc());
        }
    }

    /// Store a new Antigravity `/usage` reading and patch live Antigravity
    /// sessions' status lines without bumping `updated_at`.
    pub fn set_antigravity_usage(&self, usage: AccountUsage) {
        *self.account_usage.antigravity_reading.write().unwrap() = Some(usage);
        *self.account_usage.antigravity_error.write().unwrap() = None;
        let targets: Vec<(String, Option<String>, StatusLine)> = self
            .states
            .iter()
            .filter(|e| e.provider == Provider::Antigravity && e.mode != SessionMode::Stopped)
            .map(|e| {
                (
                    e.key().clone(),
                    e.cwd.clone(),
                    e.status_line.clone().unwrap_or_default(),
                )
            })
            .collect();
        for (session_id, cwd, mut status_line) in targets {
            self.patch_antigravity_rate_limits(&mut status_line);
            if let Some(mut entry) = self.states.get_mut(&session_id) {
                entry.status_line = Some(status_line.clone());
            }
            let _ = self.status_tx.send(StatusLineUpdate {
                session_id,
                cwd,
                status_line,
            });
        }
    }

    pub fn antigravity_usage(&self) -> Option<AccountUsage> {
        self.account_usage
            .antigravity_reading
            .read()
            .unwrap()
            .clone()
    }

    pub fn set_antigravity_usage_error(&self, err: UsageError) {
        *self.account_usage.antigravity_error.write().unwrap() = Some(AccountUsageFailure {
            kind: err.kind,
            detail: err.detail,
            at: OffsetDateTime::now_utc(),
        });
    }

    pub fn antigravity_usage_error(&self) -> Option<AccountUsageFailure> {
        self.account_usage.antigravity_error.read().unwrap().clone()
    }

    pub fn has_live_antigravity_session(&self) -> bool {
        self.states
            .iter()
            .any(|e| e.provider == Provider::Antigravity && e.mode != SessionMode::Stopped)
    }
}
