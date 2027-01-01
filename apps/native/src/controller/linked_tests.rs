//! Linked machines' rows, and this hub's, across a reconnect.
use super::*;
use serde_json::json;

/// A hub that restarted lists a session whose subagents died with it without
/// any: the engine omits an empty list. The open session is kept across that
/// read, and must not keep them.
#[tokio::test]
async fn the_open_session_loses_the_subagents_a_read_no_longer_lists() {
    for host in [None, Some("studio")] {
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        let mut ctl = ControllerLoop::new(Backend::connect(config).0);
        let id = match host {
            None => SessionId::from("s1"),
            Some(host) => crate::topology::federation::qualify(host, "s1"),
        };
        ctl.view.sessions.selected = Some(id.clone());
        let working = json!([{"sessionId":"s1","label":"Parent","mode":"responding",
            "subagents":[{"id":"a","status":"running"}]}]);
        let after = json!([{"sessionId":"s1","label":"Parent","mode":"stopped"}]);
        for (reply, children) in [(working, 1), (after, 0)] {
            match host {
                None => {
                    ctl.fleet_pending = true;
                    ctl.fleet_read(Ok(reply)).await;
                }
                Some(host) => {
                    ctl.peer_fleet_read(host.into(), Ok(reply));
                }
            }
            assert_eq!(ctl.sessions[&id].subagents.len(), children, "{host:?}");
        }
    }
}
