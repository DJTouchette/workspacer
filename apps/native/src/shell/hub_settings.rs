//! The hub's shared background and fleet settings that Settings shows
//! (keep-warm, worktree cleanup, the Fleet Manager, Diagnose), read with the
//! hub's own defaults and changed one JSON pointer at a time.
use serde_json::{Value, json};

use crate::kernel::Provider;

/// One hub setting the native Settings change, by JSON pointer into the
/// shared config. Saved as a nested patch, so the rest of its section stays.
#[derive(Clone, Debug, PartialEq)]
pub struct HubChange {
    pub pointer: &'static str,
    pub value: Value,
}

impl HubChange {
    pub fn new(pointer: &'static str, value: impl Into<Value>) -> Self {
        Self {
            pointer,
            value: value.into(),
        }
    }

    pub(crate) fn patch(&self) -> Value {
        self.pointer
            .split('/')
            .filter(|segment| !segment.is_empty())
            .rev()
            .fold(self.value.clone(), |inner, key| json!({ key: inner }))
    }

    /// Whether the saved config holds the value; numbers compare by value so
    /// a writer that stores 5 for 5.0 still counts.
    pub(crate) fn kept(&self, saved: &Value) -> bool {
        match (saved.pointer(self.pointer), &self.value) {
            (Some(Value::Number(saved)), Value::Number(sent)) => saved.as_f64() == sent.as_f64(),
            (Some(saved), sent) => saved == sent,
            (None, _) => false,
        }
    }
}

/// Providers keep-warm can warm (the hub's `WARMABLE_PROVIDERS`).
pub const KEEP_WARM_PROVIDERS: [Provider; 2] = [Provider::Claude, Provider::Codex];
/// Providers the hub accepts as `agents.managerProvider` for a Fleet Manager.
pub const MANAGER_PROVIDERS: [Provider; 5] = [
    Provider::Claude,
    Provider::Codex,
    Provider::Antigravity,
    Provider::Copilot,
    Provider::OpenCode,
];

/// The hub settings native shows in Settings → Background and Agents, with
/// the hub's own defaults applied so a missing key reads as what it does.
pub fn hub_settings(config: &Value) -> Value {
    let warm = &config["claude"]["keepWarm"];
    let providers: Vec<String> = match &warm["providers"] {
        Value::Null => vec![Provider::Claude.as_str().into()],
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => vec![],
    };
    let cleanup = &config["agents"]["artifactCleanup"];
    let manager = config["agents"]["managerProvider"]
        .as_str()
        .map(str::trim)
        .filter(|p| MANAGER_PROVIDERS.contains(&Provider::from(*p)))
        .unwrap_or(Provider::Claude.as_str());
    json!({
        "keepWarm": {
            "enabled": warm["enabled"] == true,
            "providers": providers,
            "mode": warm["mode"].as_str().unwrap_or("auto"),
            "intervalHours": warm["intervalHours"].as_f64().unwrap_or(5.0),
            "dailyAt": warm["dailyAt"].as_str().unwrap_or("08:00"),
        },
        "artifactCleanup": {
            // The scheduler runs unless `enabled` is present and not true.
            "enabled": cleanup.get("enabled").is_none_or(|e| *e == Value::Bool(true)),
            "minAgeHours": cleanup["minAgeHours"].as_f64().unwrap_or(1.0),
            "worktreeRoot": config["agents"]["worktreeRoot"].as_str().map(str::trim).unwrap_or(""),
        },
        "fleetFullAccess": config["agents"]["fleetFullAccess"] == true,
        "managerProvider": manager,
        "pollUsageOnBoot": config["usage"]["pollOnBoot"] != false,
        "checkProviderOnStartup": config["agents"]["checkProviderOnStartup"] != false,
        // Blank provider: the harness the error came from. Blank Claude
        // model: Sonnet (the hub's `diagnose::target`).
        "diagnose": {
            "provider": config["agents"]["diagnose"]["provider"].as_str().map(str::trim).unwrap_or(""),
            "claudeModel": config["agents"]["diagnose"]["models"]["claude"].as_str().map(str::trim).unwrap_or(""),
        },
    })
}

/// The hub settings Settings shows, as [`hub_settings`] reads them (the
/// hub's defaults applied); parsed in `wire::dto::shell`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HubSettings {
    pub keep_warm: KeepWarm,
    pub artifact_cleanup: ArtifactCleanup,
    pub fleet_full_access: bool,
    pub manager_provider: Provider,
    pub poll_usage_on_boot: bool,
    pub check_provider_on_startup: bool,
    /// Diagnose's provider ("" = the error's own).
    pub diagnose_provider: String,
    /// Diagnose's Claude model ("" = the hub's default, Sonnet).
    pub diagnose_claude_model: String,
}

/// `claude.keepWarm`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeepWarm {
    pub enabled: bool,
    pub providers: Vec<String>,
    /// `auto`, `interval` or `daily`.
    pub mode: String,
    pub interval_hours: f64,
    /// `HH:MM`.
    pub daily_at: String,
}

/// `agents.artifactCleanup` and the worktree root it sweeps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArtifactCleanup {
    pub enabled: bool,
    pub min_age_hours: f64,
    /// "" = the hub's default (`~/.workspacer/worktrees`).
    pub worktree_root: String,
}

/// Harnesses Settings offers for Diagnose ("" = the error's own).
pub const DIAGNOSE_PROVIDERS: [&str; 3] = ["", "claude", "codex"];
/// Claude models Settings offers for Diagnose ("" = the hub's default, Sonnet).
pub const DIAGNOSE_CLAUDE_MODELS: [&str; 3] = ["", "haiku", "opus"];

/// `dailyAt` moved by whole hours, wrapping at midnight; minutes are kept.
/// An unparseable time starts from 08:00.
pub fn shift_daily_at(at: &str, hours: i32) -> String {
    let (h, m) = at
        .split_once(':')
        .and_then(|(h, m)| Some((h.trim().parse::<i32>().ok()?, m.trim().parse::<i32>().ok()?)))
        .filter(|(h, m)| (0..24).contains(h) && (0..60).contains(m))
        .unwrap_or((8, 0));
    format!("{:02}:{:02}", (h + hours).rem_euclid(24), m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_settings_read_missing_keys_as_the_hubs_defaults() {
        let read = hub_settings(&json!({}));
        assert_eq!(
            read,
            json!({
                "keepWarm": {
                    "enabled": false,
                    "providers": ["claude"],
                    "mode": "auto",
                    "intervalHours": 5.0,
                    "dailyAt": "08:00",
                },
                "artifactCleanup": {"enabled": true, "minAgeHours": 1.0, "worktreeRoot": ""},
                "fleetFullAccess": false,
                "managerProvider": "claude",
                "pollUsageOnBoot": true,
                "checkProviderOnStartup": true,
                "diagnose": {"provider": "", "claudeModel": ""},
            })
        );
        assert_eq!(
            hub_settings(&json!({"agents": {"diagnose": {"provider": " codex ",
                "models": {"claude": "haiku"}}}}))["diagnose"],
            json!({"provider": "codex", "claudeModel": "haiku"})
        );
        let set = hub_settings(&json!({
            "claude": {"keepWarm": {"enabled": true, "providers": ["claude", "codex"],
                "mode": "daily", "intervalHours": 3, "dailyAt": "06:30"}},
            "agents": {"artifactCleanup": {"enabled": "yes", "minAgeHours": 6},
                "fleetFullAccess": true, "managerProvider": " codex ",
                "checkProviderOnStartup": false},
            "usage": {"pollOnBoot": false},
        }));
        assert_eq!(set["keepWarm"]["providers"], json!(["claude", "codex"]));
        assert_eq!(set["keepWarm"]["intervalHours"], json!(3.0));
        // Anything but `true` turns the scheduler off, like the hub's policy.
        assert_eq!(set["artifactCleanup"]["enabled"], false);
        assert_eq!(set["managerProvider"], "codex");
        assert_eq!(set["pollUsageOnBoot"], false);
        assert_eq!(set["checkProviderOnStartup"], false);
        assert_eq!(
            hub_settings(&json!({"agents": {"managerProvider": "pi"}}))["managerProvider"],
            "claude"
        );
    }
    #[test]
    fn hub_change_patches_one_path_and_verifies_it_on_readback() {
        let change = HubChange::new("/claude/keepWarm/intervalHours", 8.0);
        assert_eq!(
            change.patch(),
            json!({"claude": {"keepWarm": {"intervalHours": 8.0}}})
        );
        assert!(change.kept(&json!({"claude": {"keepWarm": {"intervalHours": 8}}})));
        assert!(!change.kept(&json!({"claude": {"keepWarm": {"intervalHours": 5}}})));
        assert!(!change.kept(&json!({})));
        let providers = HubChange::new("/claude/keepWarm/providers", json!(["codex"]));
        assert!(providers.kept(&json!({"claude": {"keepWarm": {"providers": ["codex"]}}})));
        assert_eq!(shift_daily_at("08:30", 1), "09:30");
        assert_eq!(shift_daily_at("23:00", 1), "00:00");
        assert_eq!(shift_daily_at("00:15", -1), "23:15");
        assert_eq!(shift_daily_at("noon", 1), "09:00");
    }
}
