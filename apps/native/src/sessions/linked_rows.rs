//! Linked machines' sessions as last seen, kept on this device: only the
//! machine itself can list them, so a client started while it is away would
//! show none of its chats. What a sidebar row shows is kept, its title too,
//! and none of the chat's messages; a machine that answers replaces all of its rows.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::Instant;

use crate::controller::ControllerLoop;
use crate::kernel::turn::TurnEnd;
use crate::sessions::session::Session;
use crate::topology::federation;

/// The most rows kept for one machine, the latest used first.
const MAX_ROWS: usize = 300;
/// How often what changed is written.
const WRITE_EVERY: Duration = Duration::from_secs(5);

/// Each machine's rows, by its name.
type Machines = BTreeMap<String, Vec<Value>>;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    machines: Machines,
}

pub(crate) struct LinkedRows {
    path: PathBuf,
    /// As the file has them.
    machines: Machines,
    looked: Instant,
}

/// Where this device keeps them for one hub.
pub fn path(settings: &Path, scope: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    settings
        .with_file_name("native-linked-sessions")
        .join(format!("{:x}.json", Sha256::digest(scope.as_bytes())))
}

/// What the sidebar shows of `session`, as the row it is read back from.
fn row(session: &Session) -> Value {
    let mut row = json!({
        "sessionId": session.id,
        "label": session.label,
        "cwd": session.cwd,
        "provider": session.provider,
        "transport": session.transport,
        "model": session.model,
        "paused": session.status.paused,
        "isWakeTarget": session.wake_target,
        "lookout": session.lookout,
    });
    let turn = session.last_turn.as_ref().map(|turn| {
        // Its words are the chat's.
        json!(TurnEnd {
            reason: None,
            reply: None,
            ..turn.clone()
        })
    });
    let text = |value: &str| (!value.is_empty()).then(|| json!(value));
    for (key, value) in [
        ("mode", session.mode.as_ref().map(|mode| json!(mode))),
        (
            "status",
            session.session_status.as_ref().map(|status| json!(status)),
        ),
        ("parentSessionId", text(session.parent_session_id.as_str())),
        ("continuesFrom", text(session.continues_from.as_str())),
        ("projectCwd", text(&session.project_cwd)),
        ("surfacedAt", session.surfaced_at.map(|at| json!(at))),
        (
            "startedAt",
            session.telemetry.started_at_ms.map(|at| json!(at)),
        ),
        (
            "lastActivity",
            session.telemetry.last_activity_ms.map(|at| json!(at)),
        ),
        ("lastTurn", turn),
    ] {
        if let Some(value) = value {
            row[key] = value;
        }
    }
    row
}

fn latest(row: &Value) -> i64 {
    ["surfacedAt", "lastActivity", "startedAt"]
        .iter()
        .find_map(|key| row[*key].as_i64())
        .unwrap_or(0)
}

fn stored(path: &Path) -> Machines {
    let bytes = std::fs::read(path).ok();
    let file = bytes.and_then(|bytes| serde_json::from_slice::<File>(&bytes).ok());
    file.unwrap_or_default().machines
}

impl ControllerLoop {
    /// Keep linked machines' rows at `path`, and show what it has of those
    /// that are away.
    pub(crate) fn keep_linked(&mut self, path: PathBuf) {
        let machines = stored(&path);
        self.linked_rows = Some(LinkedRows {
            path,
            machines,
            looked: Instant::now(),
        });
        self.show_linked_away();
    }

    /// The kept rows of each linked machine that is away and has not listed
    /// its sessions to this client yet.
    pub(crate) fn show_linked_away(&mut self) {
        let Some(kept) = &self.linked_rows else {
            return;
        };
        let links = &self.view.topology.peers.links;
        let rows: Vec<Value> = kept
            .machines
            .iter()
            .filter(|(host, _)| {
                !self.linked_heard.contains(*host)
                    && links.get(*host).is_some_and(|link| !link.connected)
            })
            .flat_map(|(host, rows)| {
                rows.iter().filter(move |row| {
                    Session::id_of(row).and_then(federation::host_of) == Some(host.as_str())
                })
            })
            .cloned()
            .collect();
        for row in rows {
            // One heard of since is newer.
            if let Some(id) = Session::id_of(&row).filter(|id| !self.sessions.contains_key(*id)) {
                let host = federation::host_of(id).unwrap_or_default().to_owned();
                self.view.sessions.kept_hosts.insert(host);
                self.upsert(&row);
            }
        }
    }

    /// Write the rows of the machines read since the start, when one changed.
    /// A machine still away keeps what it had; one no longer linked is
    /// forgotten. Another copy of the app may have read a machine this one
    /// has not: what the file has of those stays.
    pub(crate) fn save_linked(&mut self) {
        let Some(kept) = &mut self.linked_rows else {
            return;
        };
        let peers = &self.view.topology.peers;
        if !peers.read || kept.looked.elapsed() < WRITE_EVERY {
            return;
        }
        kept.looked = Instant::now();
        let mut machines = kept.machines.clone();
        machines.retain(|host, _| peers.links.contains_key(host));
        let mut held: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for (id, session) in &self.sessions {
            if let Some(host) = federation::host_of(id.as_str()) {
                held.entry(host).or_default().push(row(session));
            }
        }
        for host in self
            .linked_heard
            .iter()
            .filter(|h| peers.links.contains_key(*h))
        {
            let mut rows = held.remove(host.as_str()).unwrap_or_default();
            if rows.len() > MAX_ROWS {
                rows.sort_by_key(|row| std::cmp::Reverse(latest(row)));
                rows.truncate(MAX_ROWS);
            }
            machines.insert(host.clone(), rows);
        }
        if machines == kept.machines {
            return;
        }
        for (host, rows) in stored(&kept.path) {
            if peers.links.contains_key(&host) && !self.linked_heard.contains(&host) {
                machines.insert(host, rows);
            }
        }
        let file = File { machines };
        let written = serde_json::to_vec(&file)
            .map_err(Into::into)
            .and_then(|bytes| crate::sessions::kept_drafts::write_private(&kept.path, &bytes));
        match written {
            Ok(()) => kept.machines = file.machines,
            Err(error) => eprintln!("Could not keep linked machines' sessions: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::events;
    use crate::topology::federation::qualify;
    use crate::wire::{
        backend::Backend,
        bus::{Config, Event},
    };
    use anyhow::anyhow;

    fn client(path: &Path) -> ControllerLoop {
        let config = Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        let mut ctl = ControllerLoop::new(Backend::connect(config).0);
        ctl.view.shell.connected = true;
        ctl.keep_linked(path.to_owned());
        ctl
    }

    fn save(ctl: &mut ControllerLoop) {
        ctl.linked_rows.as_mut().unwrap().looked -= WRITE_EVERY;
        ctl.save_linked();
    }

    fn links(connected: bool) -> Value {
        json!([{"name":"studio","connected":connected}])
    }

    #[tokio::test]
    async fn a_client_started_while_a_machine_is_away_lists_its_sessions() {
        let dir = std::env::temp_dir().join(format!("wks-linked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = path(&dir.join("native-settings.json"), "here");
        let (one, two) = (qualify("studio", "s1"), qualify("studio", "s2"));
        let mut ctl = client(&file);
        assert!(ctl.peers_read(Ok(links(true))));
        ctl.peer_fleet_read(
            "studio".into(),
            Ok(json!([
                {"sessionId":"s1","label":"There","cwd":"/studio/repo","provider":"codex",
                 "mode":"input","surfacedAt":1_762_300_000_000_i64,
                 "lastTurn":{"outcome":"finished","reply":"the words","at":7}},
                {"sessionId":"s2","parentSessionId":"s1","mode":"stopped"},
            ])),
        );
        // Its answer was here before the window asked for them to be kept.
        ctl.keep_linked(file.clone());
        save(&mut ctl);
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("the words"),
            "nothing of the chat"
        );

        let mut ctl = client(&file);
        assert!(
            ctl.sessions.is_empty(),
            "not before it is known to be linked"
        );
        assert!(ctl.peers_read(Ok(links(false))));
        assert_eq!(ctl.sessions[&one].label, "There");
        assert_eq!(ctl.sessions[&one].surfaced_at, Some(1_762_300_000_000));
        assert_eq!(ctl.sessions[&one].last_turn.as_ref().unwrap().at, 7);
        assert_eq!(ctl.sessions[&two].parent_session_id, one);
        assert!(!ctl.view.topology.peers.reachable("studio"));
        // Still away: this start never heard from it, and forgets nothing.
        save(&mut ctl);
        assert!(
            client(&file)
                .linked_rows
                .unwrap()
                .machines
                .contains_key("studio")
        );

        // Back, it says what it has now.
        ctl.peer_fleet_read("studio".into(), Ok(json!([{"sessionId":"s1"}])));
        assert!(!ctl.sessions.contains_key(&two));
        save(&mut ctl);
        let mut ctl = client(&file);
        // A machine that goes away before it answered shows them too.
        assert!(ctl.peers_read(Ok(links(true))));
        assert!(ctl.sessions.is_empty());
        ctl.peer_fleet_read("studio".into(), Err(anyhow!("gone")));
        ctl.event(Event::Data {
            topic: events::HUB_PEER_DISCONNECTED.into(),
            data: json!({"peer":"studio"}),
            hub: None,
        })
        .await;
        assert_eq!(ctl.sessions.keys().collect::<Vec<_>>(), [&one]);

        // No longer linked: gone, here and on the next start.
        assert!(ctl.peers_read(Ok(json!([]))));
        save(&mut ctl);
        assert!(client(&file).linked_rows.unwrap().machines.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two copies of the app: what one read of a machine stays when the other,
    /// which could not reach it, writes its own.
    #[tokio::test]
    async fn another_copys_rows_are_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("wks-linked-two-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = path(&dir.join("native-settings.json"), "here");
        let links =
            |studio| json!([{"name":"studio","connected":studio},{"name":"box","connected":true}]);
        let (mut one, mut two) = (client(&file), client(&file));
        assert!(one.peers_read(Ok(links(true))));
        assert!(two.peers_read(Ok(links(false))));
        one.peer_fleet_read("studio".into(), Ok(json!([{"sessionId":"s1"}])));
        save(&mut one);
        two.peer_fleet_read("box".into(), Ok(json!([{"sessionId":"s2"}])));
        save(&mut two);
        let kept = stored(&file);
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["box", "studio"]);

        let mut next = client(&file);
        assert!(next.peers_read(Ok(links(false))));
        assert!(next.view.sessions.kept_hosts.contains("studio"));
        next.peer_fleet_read("studio".into(), Ok(json!([])));
        assert!(next.view.sessions.kept_hosts.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
