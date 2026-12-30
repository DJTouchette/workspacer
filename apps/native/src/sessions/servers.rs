//! Running servers (`sessions.servers`): the ports that programs of the
//! hub's sessions and terminals listen on, and whose each is.
use crate::kernel::SessionId;
use crate::workspace::projects::project_key;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Servers {
    /// By port.
    pub rows: Vec<Server>,
}

/// One program listening on one port of the hub's machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Server {
    pub port: u16,
    /// `localhost`, or the one address it listens on.
    pub host: String,
    /// Other machines can reach it.
    pub exposed: bool,
    pub pid: u32,
    /// What runs, as a person would call it.
    pub program: String,
    /// The folder of the session or terminal it belongs to.
    pub folder: String,
    /// The session whose agent started it.
    pub session: Option<SessionId>,
    /// The terminal it runs in, by the hub's id, and the name of the project
    /// command typed there.
    pub terminal: Option<String>,
    pub command: Option<String>,
    /// The sessions at work in `folder`.
    pub sessions: Vec<SessionId>,
}

impl Server {
    /// `localhost:5173`, as seen from the hub's machine.
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn url(&self) -> String {
        format!("http://{}/", self.address())
    }
}

impl Servers {
    /// The servers of `session`: those its agent started, and those in its
    /// folder that no other session's agent did.
    pub fn of(&self, session: &str) -> Vec<&Server> {
        let is = |id: &SessionId| id.as_str() == session;
        { self.rows.iter() }
            .filter(|server| match &server.session {
                Some(owner) => is(owner),
                None => server.sessions.iter().any(is),
            })
            .collect()
    }

    /// The servers of each folder, by folder.
    pub fn by_folder(&self) -> Vec<(String, Vec<&Server>)> {
        let mut folders = std::collections::BTreeMap::<String, Vec<&Server>>::new();
        for server in &self.rows {
            let folder = project_key(&server.folder);
            folders.entry(folder).or_default().push(server);
        }
        folders.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Reply;
    use serde_json::json;

    fn servers() -> Servers {
        Servers::parse(&json!({"servers": [
            {"port": 3000, "exposed": true, "pid": 7, "program": "vite", "cwd": "/app/web",
             "sessionId": "a", "terminalId": null, "command": null, "folder": "/app",
             "sessions": ["a", "b"]},
            {"port": 4000, "exposed": false, "pid": 8, "program": "api", "cwd": null,
             "sessionId": null, "terminalId": "t", "command": {"project": "/app", "name": "dev"},
             "folder": "/app/", "sessions": ["a", "b"]},
            {"port": 5000, "host": "192.168.1.5", "pid": 9, "program": "x", "folder": "/tree", "sessions": []},
            {"port": 70000, "program": "no such port"},
        ]}))
        .unwrap()
    }

    #[test]
    fn a_session_has_what_it_started_and_what_its_folder_shares() {
        let servers = servers();
        let ports = |id| -> Vec<u16> { servers.of(id).iter().map(|s| s.port).collect() };
        assert_eq!(ports("a"), [3000, 4000]);
        assert_eq!(ports("b"), [4000]);
        assert_eq!(ports("c"), [0u16; 0]);
        assert_eq!(servers.rows[1].command.as_deref(), Some("dev"));
        assert_eq!(servers.rows[0].url(), "http://localhost:3000/");
        assert_eq!(servers.rows[2].address(), "192.168.1.5:5000");
    }

    #[test]
    fn folders_are_one_group_however_they_are_spelled() {
        let servers = servers();
        let folders: Vec<_> = { servers.by_folder().into_iter() }
            .map(|(folder, rows)| (folder, rows.len()))
            .collect();
        assert_eq!(folders, [("/app".into(), 2), ("/tree".into(), 1)]);
        assert_eq!(Servers::parse(&json!({"ok": true})), None);
    }
}
