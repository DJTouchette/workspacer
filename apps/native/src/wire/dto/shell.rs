//! App shell replies read into the shell slice's slots: the hub's access
//! settings.
use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use super::decode::{exactly_true, lenient, object};

use crate::kernel::Provider;
use crate::requests::Reply;
use crate::shell::diagnose::Diagnosis;
use crate::shell::hub_settings::{
    ArtifactCleanup, AssistantAgent, GitServer, GitServerSettings, HubSettings, JiraSettings,
    KeepWarm,
};
use crate::shell::state::{ChildAccess, ExternalMcp, JobAccess};
use crate::shell::updates::{Downloaded, UpdateCheck};

/// `agents.childAccess`; a missing flag is off.
impl Reply for ChildAccess {
    fn parse(reply: &Value) -> Option<Self> {
        Some(ChildAccess {
            child_full_access: reply["childFullAccess"] == true,
            fleet_full_access: reply["fleetFullAccess"] == true,
        })
    }
}

/// `agents.jobAccess`; a missing flag is off.
impl Reply for JobAccess {
    fn parse(reply: &Value) -> Option<Self> {
        Some(JobAccess {
            full_access: reply["jobFullAccess"] == true,
        })
    }
}

/// `agents.externalMcp`; a missing flag is off.
impl Reply for ExternalMcp {
    fn parse(reply: &Value) -> Option<Self> {
        Some(ExternalMcp {
            ignore: reply["ignoreExternalMcp"] == true,
        })
    }
}

/// `boards.open`; no answer without an address.
impl Reply for crate::shell::boards::Opened {
    fn parse(reply: &Value) -> Option<Self> {
        let url = reply["url"].as_str().filter(|url| !url.is_empty())?;
        Some(Self {
            url: url.to_owned(),
            chromium: reply["chromium"] != false,
            here: reply["here"] == true,
        })
    }
}

/// `boards.design`: the choices as they now are.
impl Reply for crate::shell::boards::Design {
    fn parse(reply: &Value) -> Option<Self> {
        let text = |key: &str| reply[key].as_str().map(str::to_owned);
        Some(Self {
            font: text("font")?,
            width: text("width")?,
            spacing: text("spacing")?,
            keep_for: text("keepFor")?,
        })
    }
}

/// `boards.design` with `edit`: where the file is.
impl Reply for crate::shell::boards::OwnFile {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Self {
            path: reply["path"].as_str()?.to_owned(),
            here: reply["here"] == true,
        })
    }
}

/// `chats.retention`, and what every `chats.*` change answers; no answer
/// without the periods and the hub's words.
impl Reply for crate::shell::chat_retention::Retention {
    fn parse(reply: &Value) -> Option<Self> {
        use crate::shell::chat_retention::{LineTone, Wish};
        let days = |key: &str| u32::try_from(reply[key].as_u64()?).ok();
        Some(Self {
            wish: Wish {
                keep_days: days("keepDays")?,
                tool_output_days: days("toolOutputDays")?,
                backup_folder: reply["backupFolder"].as_str().unwrap_or("").to_owned(),
            },
            unconfirmed: reply["unconfirmed"] == true,
            held: reply["held"].is_object().then(|| due(&reply["held"])),
            going: reply["going"] == true,
            summary: { reply["summary"].as_array()?.iter() }
                .filter_map(|line| {
                    let text = line["text"].as_str().filter(|text| !text.is_empty())?;
                    let tone = match line["tone"].as_str() {
                        Some("loading") => LineTone::Loading,
                        Some("success") => LineTone::Success,
                        Some("warning") => LineTone::Warning,
                        Some("error") => LineTone::Error,
                        _ => LineTone::Info,
                    };
                    Some((text.to_owned(), tone))
                })
                .collect(),
        })
    }
}

/// `chats.retentionPreview`; no answer without its counts, which the user is
/// asked about.
impl Reply for crate::shell::chat_retention::Preview {
    fn parse(reply: &Value) -> Option<Self> {
        reply["chats"].as_u64()?;
        reply["toolOutputs"].as_u64()?;
        Some(Self {
            due: due(reply),
            saved: reply["saved"].as_u64().unwrap_or(0),
        })
    }
}

fn due(counts: &Value) -> crate::shell::chat_retention::Due {
    crate::shell::chat_retention::Due {
        chats: counts["chats"].as_u64().unwrap_or(0),
        tool_outputs: counts["toolOutputs"].as_u64().unwrap_or(0),
    }
}

/// `profiles.list`: the Claude rows, default first.
impl Reply for crate::shell::launch_profiles::Profiles {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// The hub settings snapshot (`crate::shell::hub_settings::hub_settings`);
/// no answer unless it is an object.
impl Reply for HubSettings {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
        let warm = &reply["keepWarm"];
        let cleanup = &reply["artifactCleanup"];
        let jira = &reply["jira"];
        Some(HubSettings {
            keep_warm: KeepWarm {
                enabled: warm["enabled"] == true,
                providers: warm["providers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                mode: warm["mode"].as_str().unwrap_or("auto").to_owned(),
                interval_hours: warm["intervalHours"].as_f64().unwrap_or(5.0),
                daily_at: warm["dailyAt"].as_str().unwrap_or("08:00").to_owned(),
            },
            artifact_cleanup: ArtifactCleanup {
                enabled: cleanup["enabled"] == true,
                min_age_hours: cleanup["minAgeHours"].as_f64().unwrap_or(1.0),
                worktree_root: text(&cleanup["worktreeRoot"]),
            },
            fleet_full_access: reply["fleetFullAccess"] == true,
            assistant: match reply["assistantAcpAgent"].as_str() {
                Some(agent) => AssistantAgent::Custom(agent.to_owned()),
                None => AssistantAgent::Provider(
                    reply["assistantProvider"]
                        .as_str()
                        .map_or(Provider::Claude, Provider::from),
                ),
            },
            poll_usage_on_boot: reply["pollUsageOnBoot"] == true,
            check_provider_on_startup: reply["checkProviderOnStartup"] == true,
            idle_pause_minutes: reply["idlePauseMinutes"]
                .as_u64()
                .unwrap_or(crate::shell::hub_settings::DEFAULT_IDLE_PAUSE_MINUTES),
            prewarm_resume: reply["prewarmResume"] == true,
            keep_awake: reply["keepAwake"] == true,
            prompt_suggestions: reply["promptSuggestions"] == true,
            shared_memory: reply["sharedMemory"] == true,
            lookout_summaries: reply["lookoutSummaries"] == true,
            simple_chat: reply["simpleChat"].as_bool(),
            lookout_cwd: text(&reply["lookoutCwd"]),
            lookout_fresh_after_idle_hours: reply["lookoutFreshAfterIdleHours"]
                .as_u64()
                .unwrap_or(crate::shell::hub_settings::DEFAULT_LOOKOUT_IDLE_HOURS),
            pull_request_auto_link: reply["pullRequestAutoLink"] == true,
            pull_request_notify_agent: reply["pullRequestNotifyAgent"] == true,
            ticket_notify_agent: reply["ticketNotifyAgent"] == true,
            browser_path: text(&reply["browserPath"]),
            browser_record: reply["browserRecord"] == true,
            browser_keep_days: reply["browserKeepDays"].as_u64().unwrap_or(7),
            browser_allow_all_sites: reply["browserAllowAllSites"] == true,
            diagnose_provider: text(&reply["diagnose"]["provider"]),
            diagnose_claude_model: text(&reply["diagnose"]["claudeModel"]),
            jira: JiraSettings {
                site: text(&jira["site"]),
                email: text(&jira["email"]),
                token_file: text(&jira["tokenFile"]),
                api: text(&jira["api"]),
                projects: jira["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                jql: text(&jira["jql"]),
            },
            acp_agents: crate::shell::acp_agents::parse(&reply["acpAgents"]),
            git_servers: GitServer::ALL.map(|kind| {
                let server = &reply["gitServers"][kind.id()];
                GitServerSettings {
                    site: text(&server["site"]),
                    token_file: text(&server["tokenFile"]),
                    projects: server["projects"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(text)
                        .collect(),
                }
            }),
        })
    }
}

/// A tested ACP agent's models; the engine's lone `default` row means that it
/// named none.
impl Reply for crate::shell::acp_agents::Tested {
    fn parse(reply: &Value) -> Option<Self> {
        let rows = reply.as_array()?;
        let named = |row: &Value| {
            let label = row["label"].as_str().filter(|l| !l.is_empty());
            label.or(row["id"].as_str()).map(str::to_owned)
        };
        let unnamed = matches!(rows.as_slice(), [only] if only["id"] == "default");
        Some(Self {
            models: match unnamed {
                true => Vec::new(),
                false => rows.iter().filter_map(named).collect(),
            },
        })
    }
}

/// A diagnose reply, or the sentence saying why it is not a diagnosis.
impl Reply for Result<Diagnosis, String> {
    fn parse(reply: &Value) -> Option<Self> {
        Some(crate::shell::diagnose::read_reply(reply))
    }
}

/// A release check; no answer unless an object.
impl Reply for UpdateCheck {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        let text = |key: &str| reply[key].as_str().map(str::to_owned);
        Some(UpdateCheck {
            update_available: reply["update_available"].as_bool(),
            installable: reply["installable"] == true,
            latest: text("latest"),
            release_url: text("release_url"),
            download_url: text("download_url"),
            asset: reply["asset"].clone(),
            install: text("install").unwrap_or_default(),
            package_hint: text("package_hint"),
            manual_reason: text("manual_reason"),
            skipped: text("skipped"),
        })
    }
}

/// A finished installer download.
impl Reply for Downloaded {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Downloaded {
            installer: reply["installer"].as_str().map(str::to_owned),
            version: reply["version"].as_str().map(str::to_owned),
        })
    }
}

/// The `agents` section of the hub's config (`config.get`, or a
/// `config.save` readback): the access switches and the provider CLI paths.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct AgentsConfig {
    #[serde(default, deserialize_with = "lenient")]
    agents: Option<Agents>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Agents {
    #[serde(default, deserialize_with = "exactly_true")]
    pub child_full_access: bool,
    #[serde(default, deserialize_with = "exactly_true")]
    pub fleet_full_access: bool,
    #[serde(default, deserialize_with = "exactly_true")]
    pub job_full_access: bool,
    #[serde(default, deserialize_with = "exactly_true")]
    pub ignore_external_mcp: bool,
    #[serde(default, deserialize_with = "lenient")]
    binaries: Option<BTreeMap<String, Value>>,
}

impl AgentsConfig {
    pub fn parse(config: &Value) -> Agents {
        object::<Self>(config).agents.unwrap_or_default()
    }
}

impl Agents {
    /// The CLI path the config names for `provider` (`""` when none).
    pub fn binary(&self, provider: &str) -> &str {
        self.binaries
            .as_ref()
            .and_then(|bins| bins.get(provider))
            .and_then(Value::as_str)
            .unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::chat_retention::{Due, LineTone, Preview, Retention, Wish};
    use serde_json::json;

    #[test]
    fn how_long_chats_are_kept_reads_whole_or_not_at_all() {
        let read = Retention::parse(&json!({
            "keepDays": 30, "toolOutputDays": 0, "backupFolder": "/b",
            "unconfirmed": true, "held": {"chats": 12, "toolOutputs": 3}, "going": true,
            "summary": [{"text": "340 chats are saved.", "tone": "success"},
                {"text": "", "tone": "error"}, {"text": "New tone.", "tone": "sparkly"}]
        }))
        .unwrap();
        assert_eq!(
            read,
            Retention {
                wish: Wish {
                    keep_days: 30,
                    tool_output_days: 0,
                    backup_folder: "/b".into()
                },
                unconfirmed: true,
                held: Some(Due {
                    chats: 12,
                    tool_outputs: 3
                }),
                going: true,
                summary: vec![
                    ("340 chats are saved.".into(), LineTone::Success),
                    ("New tone.".into(), LineTone::Info)
                ],
            }
        );
        let calm = json!({"keepDays": 0, "toolOutputDays": 90, "backupFolder": "",
            "unconfirmed": false, "held": null, "going": false, "summary": []});
        assert_eq!(Retention::parse(&calm), Some(Retention::default()));
        for broken in [
            json!({}),
            json!({"keepDays": "x", "summary": []}),
            json!(null),
        ] {
            assert!(Retention::parse(&broken).is_none());
        }
    }

    #[test]
    fn a_preview_without_its_counts_is_no_answer() {
        let counts = json!({"chats": 12, "toolOutputs": 85, "saved": 340});
        assert_eq!(
            Preview::parse(&counts),
            Some(Preview {
                due: Due {
                    chats: 12,
                    tool_outputs: 85
                },
                saved: 340
            })
        );
        assert!(Preview::parse(&json!({"chats": 12, "saved": 340})).is_none());
    }
}
