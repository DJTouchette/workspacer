use super::*;

const HUB: u32 = 10;

fn place(id: &str, cwd: &str) -> Place {
    Place {
        id: id.into(),
        cwd: cwd.into(),
        folder: cwd.into(),
        archived: false,
    }
}

/// A process: its id, parent, start, words, folder and session variable.
type Row<'a> = (u32, u32, u64, &'a str, &'a str, Option<&'a str>);

fn evidence(listening: &[(&str, u32)], rows: &[Row]) -> Evidence {
    let processes = rows
        .iter()
        .map(|(pid, parent, started, argv, cwd, session)| {
            let process = Process {
                parent: Some(*parent),
                started: *started,
                name: argv.split(' ').next().unwrap().to_owned(),
                argv: argv.split(' ').map(str::to_owned).collect(),
                cwd: Some(PathBuf::from(cwd)),
                session: session.map(str::to_owned),
            };
            (*pid, process)
        });
    Evidence {
        hub: HUB,
        home: Some("/home/dana".into()),
        listening: listening
            .iter()
            .map(|(address, pid)| (address.parse().unwrap(), *pid))
            .collect(),
        processes: processes.collect(),
        terminals: BTreeMap::from([(
            20,
            Terminal {
                place: place("shell", "/work/app"),
                command: Some(("/work/app".into(), "dev".into())),
            },
        )]),
        sessions: vec![
            place("one", "/work/app"),
            place("two", "/work/app"),
            place("tree", "/trees/app/fix"),
            place("nested", "/work/app/packages/api"),
            place("wide", "/home/dana"),
            Place {
                archived: true,
                ..place("old", "/trees/app/old")
            },
        ],
    }
}

/// Each found server as `port program session terminal folder`.
fn found(evidence: &Evidence) -> Vec<String> {
    let servers = evidence.servers();
    { servers.iter() }
        .map(|s| {
            let text = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".into());
            format!(
                "{} {} {} {} {}",
                s.port,
                s.program,
                text(&s.session_id),
                text(&s.terminal_id),
                text(&s.folder)
            )
        })
        .collect()
}

#[test]
fn a_server_belongs_to_its_terminal_then_its_session_then_its_folder() {
    let rows = [
        (HUB, 1, 5, "wks-native", "/work/app", None),
        (20, HUB, 6, "zsh", "/work/app", None),
        (21, 20, 7, "npm run dev", "/work/app/web", None),
        (
            22,
            21,
            8,
            "node /work/app/node_modules/.bin/vite",
            "/work/app/web",
            None,
        ),
        // Started by the agent in its worktree, and left behind.
        (
            30,
            1,
            9,
            "python3 -m http.server 8000",
            "/tmp",
            Some("tree"),
        ),
        // A session of another hub's, but in a folder of ours.
        (
            31,
            1,
            9,
            "ruby bin/rails server",
            "/work/app/packages/api/x",
            Some("gone"),
        ),
        (
            32,
            1,
            9,
            "/usr/bin/postgres -D data",
            "/var/lib/postgres",
            None,
        ),
        // The home folder is a session's too: that says nothing.
        (33, 1, 9, "syncthing", "/home/dana/Sync", None),
        // Left behind by a session that is long over, and one that only runs
        // where that session was.
        (34, 1, 9, "caddy run", "/trees/app/old", Some("old")),
        (35, 1, 9, "redis-server", "/trees/app/old", None),
    ];
    let listening = [
        ("127.0.0.1:5173", 22),
        ("[::1]:5173", 22),
        ("0.0.0.0:8000", 30),
        ("[::]:3000", 31),
        ("127.0.0.1:5432", 32),
        ("127.0.0.1:8384", 33),
        ("192.168.1.5:9000", 34),
        ("127.0.0.1:6379", 35),
    ];
    let evidence = evidence(&listening, &rows);
    assert_eq!(
        found(&evidence),
        [
            "3000 rails - - /work/app/packages/api",
            "5173 vite - shell /work/app",
            "8000 http.server tree - /trees/app/fix",
            "9000 caddy old - /trees/app/old",
        ]
    );
    let servers = evidence.servers();
    assert_eq!(servers[0].sessions, ["nested"]);
    assert_eq!(servers[1].sessions, ["one", "two"]);
    let command = servers[1].command.as_ref().unwrap();
    assert_eq!((&*command.project, &*command.name), ("/work/app", "dev"));
    let exposed: Vec<bool> = servers.iter().map(|server| server.exposed).collect();
    assert_eq!(exposed, [true, false, true, true]);
    let hosts: Vec<_> = servers.iter().map(|server| &*server.host).collect();
    assert_eq!(
        hosts,
        ["localhost", "localhost", "localhost", "192.168.1.5"]
    );
}

/// The hub, its helpers and the agents listen for themselves.
#[test]
fn what_listens_for_the_app_itself_is_left_out() {
    let rows = [
        (HUB, 1, 5, "wks-native", "/work/app", None),
        (40, HUB, 6, "chromium", "/work/app", None),
        (41, HUB, 6, "my-agent --acp", "/work/app", Some("one")),
        (42, 41, 7, "claude", "/work/app", Some("one")),
        (
            43,
            1,
            7,
            "node /x/@openai/codex/bin/codex.js",
            "/work/app",
            None,
        ),
        (44, 41, 8, "bun run server.ts", "/work/app", Some("one")),
        // An agent under its shim, as by default, and what it started.
        (45, 1, 6, "/x/wks-shim", "/", Some("one")),
        (46, 45, 7, "my-agent --acp", "/work/app", Some("one")),
        (47, 46, 8, "vite", "/work/app", Some("one")),
        // One run by hand in a terminal.
        (20, HUB, 6, "zsh", "/work/app", None),
        (48, 20, 7, "codex login", "/work/app", None),
    ];
    let listening = [
        ("127.0.0.1:1", HUB),
        ("127.0.0.1:2", 40),
        ("127.0.0.1:3", 41),
        ("127.0.0.1:4", 42),
        ("127.0.0.1:5", 43),
        ("127.0.0.1:6", 44),
        ("127.0.0.1:7", 45),
        ("127.0.0.1:8", 46),
        ("127.0.0.1:9", 47),
        ("127.0.0.1:10", 48),
    ];
    assert_eq!(
        found(&evidence(&listening, &rows)),
        ["6 server one - /work/app", "9 vite one - /work/app"]
    );
}

#[test]
fn workers_on_one_port_are_one_server() {
    let rows = [
        (50, 1, 5, "gunicorn app", "/work/app", None),
        (51, 50, 6, "gunicorn app", "/work/app", None),
        (52, 50, 6, "gunicorn app", "/work/app", None),
    ];
    let listening = [
        ("127.0.0.1:8000", 52),
        ("127.0.0.1:8000", 50),
        ("127.0.0.1:8000", 51),
    ];
    let servers = evidence(&listening, &rows).servers();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].pid, 50);
}

/// Windows gives a dead parent's id to a later process.
#[test]
fn a_younger_process_is_no_parent() {
    let rows = [
        (20, HUB, 9, "zsh", "/work/app", None),
        (22, 20, 8, "vite", "/else/where", None),
    ];
    assert!(found(&evidence(&[("127.0.0.1:5173", 22)], &rows)).is_empty());
}

#[test]
fn a_program_is_called_what_a_person_calls_it() {
    for (argv, name) in [
        (&["/usr/bin/node", "--inspect", "/x/.bin/vite"][..], "vite"),
        (&["node", "-r", "dotenv/config", "server.js"], "server"),
        (&["node", "-e", "secret()"], "node"),
        (&["python3.12", "manage.py", "runserver"], "manage"),
        (&["python3", "-m", "uvicorn", "app:app"], "uvicorn"),
        (&["next-server (v15.1.0)"], "next-server"),
        (
            &[r"C:\Program Files\nodejs\node.exe", r"C:\x\vite.js"],
            "vite",
        ),
        (&["php", "artisan", "serve"], "artisan"),
        (&["php", "-S", "localhost:8000"], "php"),
        (&["python", "-mhttp.server", "8000"], "http.server"),
        (&["python", "-W", "ignore", "app.py"], "app"),
        (&["python", "-uc", "key='a/b'"], "python"),
        (&["node", "--env-file", ".env", "server.js"], "server"),
        (&["node", "--unknown", "hunter2", "server.js"], "node"),
        (&["node", "-pe", "secret/key"], "node"),
        (&["bun", "run", "--port", "3000"], "bun"),
        (&["ruby", "bin/rails", "server"], "rails"),
        (
            &["nginx: master process nginx -c /etc/nginx/x.conf"],
            "nginx",
        ),
        (&["gunicorn: master [app:app]"], "gunicorn"),
        (&["srv --db postgres://u:p@h/hunter2"], "srv"),
        (&["/usr/bin/srv --db postgres://u:p@h/hunter2"], "srv"),
        (&["/opt/My App/server"], "server"),
        (&["node", "--token", "a/bin/hunter2"], "node"),
        (&["./target/debug/api", "--token", "hunter2"], "api"),
        (&[], ""),
    ] {
        let argv: Vec<String> = argv.iter().map(|word| (*word).to_owned()).collect();
        assert_eq!(program(&argv), name, "{argv:?}");
    }
}

#[test]
fn the_ports_are_read_from_what_each_system_prints() {
    let addresses = |found: Vec<(SocketAddr, u32)>| -> Vec<String> {
        { found.iter() }
            .map(|(at, pid)| format!("{at} {pid}"))
            .collect()
    };
    let lsof = "p501\nf23\nn*:3000\nf24\nn[::1]:5173\np77\nf5\nn127.0.0.1:8080\n";
    assert_eq!(
        addresses(from_lsof(lsof)),
        ["0.0.0.0:3000 501", "[::1]:5173 501", "127.0.0.1:8080 77"]
    );
    let netstat = "\r
Aktive Verbindungen\r
\r
  Proto  Lokale Adresse         Remoteadresse          Status           PID\r
  TCP    0.0.0.0:3000           0.0.0.0:0              ABHÖREN         4711\r
  TCP    127.0.0.1:3000         127.0.0.1:50123        HERGESTELLT     4711\r
  TCP    [::1]:5173             [::]:0                 ABHÖREN         12\r
  UDP    0.0.0.0:5353           *:*                                    900\r
";
    assert_eq!(
        addresses(from_netstat(netstat)),
        ["0.0.0.0:3000 4711", "[::1]:5173 12"]
    );
}

/// This machine's own way of listing ports finds a real listener.
#[tokio::test]
async fn a_port_this_process_opens_is_found() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = socket.local_addr().unwrap();
    let me = std::process::id();
    let found = listening().await.unwrap();
    assert!(found.contains(&(at, me)), "{at} {me} in {found:?}");
    let processes = processes(&BTreeSet::from([me]));
    let own = &processes[&me];
    assert_eq!(own.cwd, Some(on_disk(&std::env::current_dir().unwrap())));
    assert!(program(&own.argv).starts_with("workspacer_hub"), "{own:?}");
    assert!(processes.contains_key(&own.parent.unwrap()));
}

/// A server and its worker hold the same socket: both are found, so the list
/// can name the server.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_process_that_holds_a_port_is_found() {
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = socket.local_addr().unwrap();
    let held = std::os::fd::OwnedFd::from(socket.try_clone().unwrap());
    let mut worker = std::process::Command::new("sleep");
    let mut worker = worker.arg("60").stdin(held).spawn().unwrap();
    let found = listening().await.unwrap();
    worker.kill().unwrap();
    worker.wait().unwrap();
    for pid in [std::process::id(), worker.id()] {
        assert!(found.contains(&(at, pid)), "{at} {pid} in {found:?}");
    }
}
