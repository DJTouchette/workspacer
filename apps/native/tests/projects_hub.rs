#![cfg(feature = "rust-hub")]
//! Project reads and writes against a real, isolated Rust hub: its config
//! service (lock, wholesale `projects`, readback), filesystem and git
//! handlers. No provider is started.
use serde_json::Value;
use std::{path::Path, sync::Arc, time::Duration};
use wks_native::requests::{ContextRequest, Policy};
use wks_native::{
    controller::{Command, Controller, View},
    embedded::{EmbeddedBackend, Mode, RustOptions},
    requests::SessionsRequest,
    requests::ShellRequest,
    requests::WorkspaceRequest,
    shell::hub_settings::HubChange,
    workspace::projects::{self, Inspection, Patch, Registry, RegistryEntry},
    workspace::requests::{GitAction, LinesAction},
};

/// A registry request as it settled: why it failed, and the snapshot it
/// answered (empty when it failed).
struct Settled {
    error: Option<String>,
    registry: Arc<Registry>,
}

/// The registry slot request `key` settles in.
fn registry_slot<'a>(
    view: &'a View,
    key: &str,
) -> &'a wks_native::requests::Slot<Registry, WorkspaceRequest> {
    match key {
        "projects" => &view.workspace.projects,
        "project-save" => &view.workspace.project_save,
        "project-touch" => &view.workspace.project_touch,
        other => panic!("{other} is not a registry request"),
    }
}

/// `key`'s entry in the snapshot.
fn entry<'a>(registry: &'a Registry, key: &str) -> &'a RegistryEntry {
    registry
        .projects
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, entry)| entry)
        .unwrap_or_else(|| panic!("{key} is not in {registry:?}"))
}

/// The registry's `projects` as a config file would hold them (the fields
/// the client reads; a test re-adds anything else it wrote itself).
fn disk_projects(registry: &Registry) -> Value {
    let mut projects = serde_json::Map::new();
    for (key, entry) in &registry.projects {
        let mut fields = serde_json::Map::new();
        if let Some(label) = &entry.label {
            fields.insert("label".into(), label.clone().into());
        }
        if let Some(favourite) = entry.favourite {
            fields.insert("favourite".into(), favourite.into());
        }
        if let Some(at) = entry.last_opened {
            fields.insert("lastOpened".into(), at.into());
        }
        projects.insert(key.clone(), Value::Object(fields));
    }
    Value::Object(projects)
}

async fn settle(controller: &Controller, key: &'static str, after: u64) -> Settled {
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let view: Arc<View> = views.borrow_and_update().clone();
            let slot = registry_slot(&view, key);
            if !slot.loading && slot.number > after {
                return Settled {
                    error: slot.error.clone(),
                    registry: slot.value.clone().unwrap_or_default(),
                };
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{key} never completed"))
}

async fn run(controller: &Controller, request: impl Into<ContextRequest>) -> Settled {
    let request = request.into();
    let key = request.key();
    let before = registry_slot(&controller.views.borrow(), key).number;
    controller.command(Command::Request(request)).unwrap();
    settle(controller, key, before).await
}

/// Send `request` and return the first view in which it has settled, for a
/// request whose answer is a typed slot.
async fn run_view(controller: &Controller, request: impl Into<ContextRequest>) -> Arc<View> {
    let request = request.into();
    let key = request.key();
    let mut views = controller.views.clone();
    let before = views.borrow().status(key).map_or(0, |s| s.number);
    controller.command(Command::Request(request)).unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let view: Arc<View> = views.borrow_and_update().clone();
            if view
                .status(key)
                .is_some_and(|s| !s.loading && s.number > before)
            {
                return view;
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{key} never completed"))
}

fn git(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[tokio::test]
async fn projects_round_trip_through_the_hubs_shared_config() {
    let root = std::env::temp_dir().join(format!(
        "wks-native-projects-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    let config_file = options.config_dir.join("config.yaml");
    let repo = options.home_dir.join("repo");
    let plain = options.home_dir.join("plain");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&plain).unwrap();
    git(&repo, &["init", "-q", "-b", "trunk"]);
    // An unborn branch has no name `git rev-parse` will give; commit first.
    std::fs::write(repo.join("README"), "fixture").unwrap();
    git(&repo, &["add", "README"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    std::fs::write(repo.join("new.txt"), "untracked").unwrap();

    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();

    // A project the desktop configured with identity the native client must
    // carry through its wholesale rewrite.
    let other = run(&controller, WorkspaceRequest::Projects).await;
    assert!(other.error.is_none(), "{:?}", other.error);
    let repo_path = repo.to_string_lossy().into_owned();
    let plain_path = plain.to_string_lossy().into_owned();
    let saved = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: repo_path.clone(),
            change: Patch::Pin(true),
        },
    )
    .await;
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let rows = projects::list(Some(&*saved.registry), &[], &[]);
    assert_eq!(rows[0].path, projects::project_key(&repo_path));
    assert!(rows[0].favourite);

    // Another writer (the desktop) adds a configured project between our
    // writes. JSON is YAML, so the hub reads it like its own file.
    let mut disk = disk_projects(&saved.registry);
    disk["/elsewhere/desktop-project"] =
        serde_json::json!({"label": "Desktop", "worktreeSetup": ["make"]});
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(
        &config_file,
        serde_json::to_string(&serde_json::json!({"projects": disk})).unwrap(),
    )
    .unwrap();

    let touched = run(
        &controller,
        WorkspaceRequest::TouchProject {
            path: plain_path.clone(),
            at: 1_700_000_000_000,
        },
    )
    .await;
    assert!(touched.error.is_none(), "{:?}", touched.error);
    let hub = &touched.registry;
    let key = projects::project_key(&repo_path);
    assert_eq!(entry(hub, &key).favourite, Some(true));
    assert_eq!(
        entry(hub, &projects::project_key(&plain_path)).last_opened,
        Some(1_700_000_000_000)
    );
    assert_eq!(
        entry(hub, "/elsewhere/desktop-project").label.as_deref(),
        Some("Desktop"),
        "a fresh read precedes every wholesale write"
    );
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(
        text.contains("desktop-project") && text.contains(&key) && text.contains("1700000000000")
    );

    // Configured projects are never deleted from this client.
    let refused = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: "/elsewhere/desktop-project".into(),
            change: Patch::Remove,
        },
    )
    .await;
    assert!(refused.error.unwrap().contains("Settings"));
    let removed = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: plain_path.clone(),
            change: Patch::Remove,
        },
    )
    .await;
    assert!(removed.error.is_none(), "{:?}", removed.error);
    assert!(
        projects::list(Some(&*removed.registry), &[], &[])
            .iter()
            .all(|p| !projects::same_dir(p.path.as_str(), &plain_path))
    );

    // An older desktop's legacy-only pin/recent, then a pin and a launch
    // touch accepted together: one serialized round each, so neither
    // wholesale save erases the other.
    let legacy = "/elsewhere/legacy-only";
    let mut disk = disk_projects(&removed.registry);
    disk["/elsewhere/desktop-project"]["label"] = "Desktop".into();
    disk["/elsewhere/desktop-project"]["worktreeSetup"] = serde_json::json!(["make"]);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(
        &config_file,
        serde_json::to_string(&serde_json::json!({
            "projects": disk,
            "directories": {"favourites": [legacy], "recent": [legacy, "/elsewhere/old"]}
        }))
        .unwrap(),
    )
    .unwrap();
    let view = controller.views.borrow().clone();
    let (save_before, touch_before) = (
        view.workspace.project_save.number,
        view.workspace.project_touch.number,
    );
    controller
        .command(Command::Request(
            wks_native::requests::ContextRequest::Workspace(WorkspaceRequest::SaveProject {
                path: plain_path.clone(),
                change: Patch::Pin(true),
            }),
        ))
        .unwrap();
    controller
        .command(Command::Request(
            wks_native::requests::ContextRequest::Workspace(WorkspaceRequest::TouchProject {
                path: repo_path.clone(),
                at: 1_800_000_000_000,
            }),
        ))
        .unwrap();
    let pinned = settle(&controller, "project-save", save_before).await;
    let touched = settle(&controller, "project-touch", touch_before).await;
    assert!(pinned.error.is_none(), "{:?}", pinned.error);
    assert!(touched.error.is_none(), "{:?}", touched.error);
    let reread = run(&controller, WorkspaceRequest::Projects).await;
    let map = &reread.registry;
    assert_eq!(
        entry(map, &projects::project_key(&plain_path)).favourite,
        Some(true)
    );
    assert_eq!(entry(map, &key).last_opened, Some(1_800_000_000_000));
    assert_eq!(entry(map, &key).favourite, Some(true));
    assert_eq!(
        entry(map, "/elsewhere/desktop-project").label.as_deref(),
        Some("Desktop")
    );

    let forgotten = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: legacy.into(),
            change: Patch::Remove,
        },
    )
    .await;
    assert!(forgotten.error.is_none(), "{:?}", forgotten.error);
    assert!(forgotten.registry.favourites.is_empty());
    assert_eq!(forgotten.registry.recent, ["/elsewhere/old"]);
    assert!(
        projects::list(Some(&*forgotten.registry), &[], &[])
            .iter()
            .all(|p| p.path != legacy)
    );
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(!text.contains("legacy-only") && text.contains("desktop-project"));

    // Imported aliases survive config loading, but all must be removed and
    // metadata on other aliases must survive queued recency writes on disk.
    let mut imported = disk_projects(&forgotten.registry);
    imported["/elsewhere/desktop-project"]["worktreeSetup"] = serde_json::json!(["make"]);
    imported["/imported/"] = serde_json::json!({"lastOpened":1});
    imported["/imported//"] = serde_json::json!({"favourite":true});
    imported["/protected/"] = serde_json::json!({"label":"Keep alias","workflowId":"wf"});
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(
        &config_file,
        serde_json::to_string(&serde_json::json!({
            "projects":imported,"directories":{"recent":["/imported/"],"favourites":["/imported"]}
        }))
        .unwrap(),
    )
    .unwrap();
    let before = controller.views.borrow().workspace.touch_receipts.len();
    for (path, at) in [
        ("/protected", 900),
        ("/queued-other", 800),
        ("/protected", 700),
    ] {
        controller
            .command(Command::Request(
                wks_native::requests::ContextRequest::Workspace(WorkspaceRequest::TouchProject {
                    path: path.into(),
                    at,
                }),
            ))
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut views = controller.views.clone();
        while views.borrow_and_update().workspace.touch_receipts.len() < before + 3 {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let receipts = controller.views.borrow().workspace.touch_receipts.clone();
    assert!(receipts.iter().skip(before).all(|r| r.error.is_none()));
    let protected = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: "/protected".into(),
            change: Patch::Remove,
        },
    )
    .await;
    assert!(protected.error.as_deref().unwrap().contains("settings"));
    let removed = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: "/imported".into(),
            change: Patch::Remove,
        },
    )
    .await;
    assert!(removed.error.is_none(), "{:?}", removed.error);
    assert_eq!(
        entry(&removed.registry, "/protected/").label.as_deref(),
        Some("Keep alias")
    );
    assert_eq!(
        entry(&removed.registry, "/protected/").last_opened,
        Some(900)
    );
    assert_eq!(
        entry(&removed.registry, "/queued-other").last_opened,
        Some(800)
    );
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(!text.contains("/imported"));
    assert!(text.contains("Keep alias") && text.contains("900"));
    // Fields the client does not read survive its wholesale writes.
    assert!(text.contains("workflowId: wf"), "{text}");

    // What the hub reports about folders before a launch.
    let inspect = |path: String| {
        let controller = controller.clone();
        async move {
            let view = run_view(&controller, WorkspaceRequest::InspectProject { path }).await;
            let state = &view.workspace.inspect;
            assert!(state.error.is_none(), "{:?}", state.error);
            state.ready().unwrap().clone()
        }
    };
    assert_eq!(
        inspect(repo_path.clone()).await,
        Inspection::Repository {
            branch: Some("trunk".into()),
            changes: 1,
            behind: 0,
            unborn: false,
        }
    );
    assert_eq!(inspect(plain_path.clone()).await, Inspection::NotRepository);
    assert!(matches!(
        inspect(root.join("missing").to_string_lossy().into_owned()).await,
        Inspection::Missing(_)
    ));

    // The hub's folder browser lists children and names its parent.
    let listing = run_view(
        &controller,
        WorkspaceRequest::BrowseFolders {
            path: repo_path.clone(),
        },
    )
    .await;
    let listing = listing.workspace.browse.ready().unwrap().clone();
    assert!(listing.dirs.is_empty(), "hidden .git is not offered");
    assert_eq!(
        Path::new(&listing.parent),
        std::fs::canonicalize(repo.parent().unwrap()).unwrap()
    );
    let home = run_view(
        &controller,
        WorkspaceRequest::BrowseFolders {
            path: String::new(),
        },
    )
    .await;
    let home = home.workspace.browse.ready().unwrap().clone();
    assert!(home.dirs.contains(&"plain".to_owned()) && home.dirs.contains(&"repo".to_owned()));

    drop(views);
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// A project's name and icon through the real hub: the icon URL is fetched
/// by the hub's own `ui.downloadProjectIcon` (here from a loopback
/// fixture, never the internet), stored content-addressed, recorded as the
/// desktop's `favicon` + `iconFile` on every alias, and read back through
/// `ui.asset` as a small PNG. Reset removes the fields and keeps the pin.
#[tokio::test]
async fn project_identity_and_icon_round_trip_through_the_hub() {
    use std::io::{Read, Write};
    let root = std::env::temp_dir().join(format!(
        "wks-native-identity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    let config_file = options.config_dir.join("config.yaml");
    let icons_dir = options.config_dir.join("project-icons");

    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(32, 32)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let png = png.into_inner();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = png.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                served.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&served).unwrap();
        }
    });

    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    // Another client's aliases and metadata for the same directory.
    std::fs::write(
        &config_file,
        serde_json::to_string(&serde_json::json!({"projects": {
            "/work/app": {"favourite": true, "color": "#336699"},
            "/work/app/": {"workflowId": "wf"}
        }}))
        .unwrap(),
    )
    .unwrap();
    let url = format!("http://127.0.0.1:{port}/favicon.png");
    let saved = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: "/work/app".into(),
            change: Patch::Identity(projects::Identity {
                label: "My App".into(),
                icon: "🦀".into(),
                favicon: url.clone(),
                icon_file: String::new(),
            }),
        },
    )
    .await;
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let map = &saved.registry;
    let file = entry(map, "/work/app").icon_file.clone().unwrap();
    assert!(file.ends_with(".png") && file.len() == 36, "{file}");
    assert_eq!(std::fs::read(icons_dir.join(&file)).unwrap(), png);
    for alias in ["/work/app", "/work/app/"] {
        let identity = entry(map, alias);
        assert_eq!(identity.label.as_deref(), Some("My App"));
        assert_eq!(identity.icon.as_deref(), Some("🦀"));
        assert_eq!(identity.favicon.as_deref(), Some(url.as_str()));
        assert_eq!(identity.icon_file.as_deref(), Some(file.as_str()));
    }
    assert_eq!(entry(map, "/work/app").color, Some(0x336699));
    assert_eq!(entry(map, "/work/app").favourite, Some(true));
    assert!(
        std::fs::read_to_string(&config_file)
            .unwrap()
            .contains("workflowId: wf")
    );
    let row = projects::list(Some(&*saved.registry), &[], &[])
        .into_iter()
        .find(|p| p.path == "/work/app")
        .unwrap();
    assert_eq!(row.title(), "My App");
    assert_eq!(row.icon_file.as_deref(), Some(file.as_str()));

    let view = run_view(
        &controller,
        WorkspaceRequest::ProjectIcons {
            files: vec![file.clone(), "ffffffffffffffffffffffffffffffff.png".into()],
        },
    )
    .await;
    let icons = &view.workspace.icons;
    assert!(icons.error.is_none(), "{:?}", icons.error);
    let icons = icons.ready().unwrap();
    assert!(icons.0[&file].as_ref().is_some_and(|png| !png.is_empty()));
    assert!(
        icons.0["ffffffffffffffffffffffffffffffff.png"].is_none(),
        "a missing icon is reported per file"
    );

    // A refused download (not an image) saves nothing.
    let refused = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: "/work/app".into(),
            change: Patch::Identity(projects::Identity {
                label: "Renamed".into(),
                favicon: "http://127.0.0.1:9/unreachable.png".into(),
                ..Default::default()
            }),
        },
    )
    .await;
    assert!(refused.error.unwrap().contains("download"));
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(text.contains("My App") && !text.contains("Renamed"));

    let reset = run(
        &controller,
        WorkspaceRequest::SaveProject {
            path: "/work/app".into(),
            change: Patch::Identity(projects::Identity::default()),
        },
    )
    .await;
    assert!(reset.error.is_none(), "{:?}", reset.error);
    let app = entry(&reset.registry, "/work/app");
    assert_eq!(
        (&app.label, &app.icon, &app.favicon, &app.icon_file),
        (&None, &None, &None, &None),
        "the identity is reset"
    );
    assert_eq!((app.favourite, app.color), (Some(true), Some(0x336699)));
    let alias = entry(&reset.registry, "/work/app/");
    assert_eq!(
        (&alias.label, &alias.icon, alias.favourite, alias.color),
        (&None, &None, None, None)
    );
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(text.contains("workflowId: wf"), "{text}");

    drop(views);
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Settings → Providers → Child sessions start with full access reads and writes
/// the hub's shared `agents.childFullAccess` (deep-merged, verified on
/// readback) and leaves the rest of `agents` alone.
#[tokio::test]
async fn child_access_setting_round_trips_through_the_hub() {
    let root = std::env::temp_dir().join(format!(
        "wks-native-child-access-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    let config_file = options.config_dir.join("config.yaml");
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let child = |view: &View| view.shell.child_access.clone();
    let read = child(&*run_view(&controller, ShellRequest::ChildAccess { set: None }).await);
    assert!(read.error.is_none(), "{:?}", read.error);
    assert!(
        !read.ready().unwrap().child_full_access,
        "off unless chosen"
    );
    let on = child(&*run_view(&controller, ShellRequest::ChildAccess { set: Some(true) }).await);
    assert!(on.error.is_none(), "{:?}", on.error);
    assert!(on.ready().unwrap().child_full_access);
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(text.contains("childFullAccess: true"), "{text}");
    let reread = child(&*run_view(&controller, ShellRequest::ChildAccess { set: None }).await);
    let reread = reread.ready().unwrap();
    assert!(reread.child_full_access);
    assert!(!reread.fleet_full_access);
    let job_access = |view: &View| view.shell.job_access.ready().map(|a| a.full_access);
    let jobs = run_view(&controller, ShellRequest::JobAccess { set: Some(true) }).await;
    assert_eq!(job_access(&jobs), Some(true));
    let jobs = run_view(&controller, ShellRequest::JobAccess { set: None }).await;
    assert_eq!(
        job_access(&jobs),
        Some(true),
        "persisted beside childFullAccess"
    );
    let ignore = |view: &View| view.shell.external_mcp.ready().map(|m| m.ignore);
    let mcp = run_view(&controller, ShellRequest::ExternalMcp { set: Some(true) }).await;
    assert_eq!(ignore(&mcp), Some(true));
    let mcp = run_view(&controller, ShellRequest::ExternalMcp { set: None }).await;
    assert_eq!(ignore(&mcp), Some(true), "persisted in agents");
    let off = child(&*run_view(&controller, ShellRequest::ChildAccess { set: Some(false) }).await);
    assert!(off.error.is_none(), "{:?}", off.error);
    assert!(!off.ready().unwrap().child_full_access);

    // Settings → Background: every path a bus `config.save` must keep (none
    // is host-trusted), each verified on readback and persisted.
    let hub = |view: &View| view.shell.hub_settings.clone();
    let read = hub(&*run_view(&controller, ShellRequest::HubSettings { set: None }).await);
    assert!(read.error.is_none(), "{:?}", read.error);
    assert!(!read.ready().unwrap().keep_warm.enabled, "off by default");
    for change in [
        HubChange::new("/claude/keepWarm/enabled", true),
        HubChange::new(
            "/claude/keepWarm/providers",
            serde_json::json!(["claude", "codex"]),
        ),
        HubChange::new("/claude/keepWarm/mode", "daily"),
        HubChange::new("/claude/keepWarm/dailyAt", "06:30"),
        HubChange::new("/claude/keepWarm/intervalHours", 8.0),
        HubChange::new("/agents/artifactCleanup/enabled", false),
        HubChange::new("/agents/artifactCleanup/minAgeHours", 6.0),
        HubChange::new("/agents/fleetFullAccess", true),
        HubChange::new("/agents/managerProvider", "codex"),
        HubChange::new("/agents/checkProviderOnStartup", false),
        HubChange::new("/usage/pollOnBoot", false),
    ] {
        let pointer = change.pointer;
        let saved =
            hub(&*run_view(&controller, ShellRequest::HubSettings { set: Some(change) }).await);
        assert!(saved.error.is_none(), "{pointer}: {:?}", saved.error);
    }
    let reread = hub(&*run_view(&controller, ShellRequest::HubSettings { set: None }).await);
    let v = reread.ready().unwrap();
    assert!(v.keep_warm.enabled);
    assert_eq!(v.keep_warm.providers, ["claude", "codex"]);
    assert_eq!(v.keep_warm.mode, "daily");
    assert_eq!(v.keep_warm.daily_at, "06:30");
    assert_eq!(v.keep_warm.interval_hours, 8.0);
    assert!(!v.artifact_cleanup.enabled);
    assert_eq!(v.artifact_cleanup.min_age_hours, 6.0);
    assert!(v.fleet_full_access);
    assert_eq!(v.manager_provider, "codex");
    assert!(!v.check_provider_on_startup);
    assert!(!v.poll_usage_on_boot);
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(
        text.contains("dailyAt: 06:30") || text.contains("dailyAt: '06:30'"),
        "{text}"
    );
    // Simplified chat: read on connecting (nobody has chosen), and a change made
    // by another client arrives without being asked for.
    assert_eq!(v.simple_chat, None);
    let phone = host.controller();
    let mut phone_views = phone.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !phone_views.borrow_and_update().shell.connected {
            phone_views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    for on in [true, false] {
        let change = HubChange::new("/ui/simpleChat", on);
        let saved = hub(&*run_view(&phone, ShellRequest::HubSettings { set: Some(change) }).await);
        assert!(saved.error.is_none(), "{:?}", saved.error);
        tokio::time::timeout(Duration::from_secs(10), async {
            while hub(&views.borrow_and_update())
                .ready()
                .and_then(|h| h.simple_chat)
                != Some(on)
            {
                views.changed().await.unwrap();
            }
        })
        .await
        .expect("the other client's change arrives");
    }
    drop(phone_views);
    drop(phone);
    // Siblings in `agents` survived the nested patches.
    let still = run_view(&controller, ShellRequest::JobAccess { set: None }).await;
    assert_eq!(job_access(&still), Some(true));
    drop(views);
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Settings → Providers → Name sessions automatically / Title model read and
/// write the hub's shared `agents.autoTitle` one field at a time (deep-merged,
/// verified on readback), so a harness's model survives switching the
/// provider, and the legacy single `model` stays in step the way desktop
/// Settings keeps it.
#[tokio::test]
async fn title_settings_round_trip_through_the_hub() {
    use wks_native::sessions::titles::TitleChange;
    let root = std::env::temp_dir().join(format!(
        "wks-native-titles-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    std::fs::create_dir(&options.home_dir).unwrap();
    options.usage_poll_on_boot = Some(false);
    let config_file = options.config_dir.join("config.yaml");
    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let titles = |view: &View| view.sessions.titles.clone();
    let read = titles(&*run_view(&controller, SessionsRequest::Titles { set: None }).await);
    assert!(read.error.is_none(), "{:?}", read.error);
    // Shared defaults: on, each agent's own harness, the legacy Claude alias.
    let value = read.ready().unwrap();
    assert!(value.enabled);
    assert_eq!(value.provider, "");
    assert_eq!(value.legacy_model, "haiku");
    for change in [
        TitleChange::Model {
            provider: "claude".into(),
            model: "claude-haiku-4-5".into(),
        },
        TitleChange::Provider("codex".into()),
        TitleChange::Model {
            provider: "codex".into(),
            model: "gpt-5.4-mini".into(),
        },
        TitleChange::Enabled(false),
    ] {
        let saved =
            titles(&*run_view(&controller, SessionsRequest::Titles { set: Some(change) }).await);
        assert!(saved.error.is_none(), "{:?}", saved.error);
    }
    let reread = titles(&*run_view(&controller, SessionsRequest::Titles { set: None }).await);
    let reread = reread.ready().unwrap();
    assert!(!reread.enabled);
    assert_eq!(reread.provider, "codex");
    assert_eq!(reread.models["codex"], "gpt-5.4-mini");
    assert_eq!(
        reread.models["claude"], "claude-haiku-4-5",
        "a harness's model survives choosing another provider"
    );
    assert_eq!(reread.legacy_model, "gpt-5.4-mini");
    let text = std::fs::read_to_string(&config_file).unwrap();
    assert!(text.contains("provider: codex"), "{text}");
    // Back to each agent's own harness with titles on.
    for change in [
        TitleChange::Provider(String::new()),
        TitleChange::Enabled(true),
    ] {
        assert!(
            titles(&*run_view(&controller, SessionsRequest::Titles { set: Some(change) }).await)
                .error
                .is_none()
        );
    }
    let last = titles(&*run_view(&controller, SessionsRequest::Titles { set: None }).await);
    let last = last.ready().unwrap();
    assert_eq!((last.provider.as_str(), last.enabled), ("", true));
    drop(views);
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

/// Changes against the hub's own git handlers: the Branch view's base, every
/// kind of file and each file's diff as it asks for it, then lines of a diff
/// staged, discarded and put back.
#[tokio::test]
async fn a_branch_is_reviewed_against_its_base_through_the_hub() {
    let root = std::env::temp_dir().join(format!(
        "wks-native-branch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut options = RustOptions::isolated(root.join("state")).unwrap();
    options.home_dir = root.join("home");
    options.usage_poll_on_boot = Some(false);
    let repo = options.home_dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "fixture"]);
    git(&repo, &["config", "user.email", "fixture@example.invalid"]);
    // Windows' git converts line endings by default, and lines are not picked in
    // a file that mixes them then (the hub's own tests cover that).
    git(&repo, &["config", "core.autocrlf", "false"]);
    let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    std::fs::write(repo.join("old.txt"), &old).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["checkout", "-q", "-b", "wks/fix"]);
    git(&repo, &["mv", "old.txt", "new.txt"]);
    std::fs::write(repo.join("new.txt"), format!("{old}committed\n")).unwrap();
    git(&repo, &["commit", "-q", "-am", "agent"]);
    std::fs::write(repo.join("new.txt"), format!("{old}committed\nnot yet\n")).unwrap();
    std::fs::write(repo.join("notes.md"), "note\n").unwrap();

    let host = EmbeddedBackend::start(Mode::Rust(options)).unwrap();
    tokio::time::timeout(Duration::from_secs(30), host.ready())
        .await
        .unwrap()
        .unwrap();
    let controller = host.controller();
    let mut views = controller.views.clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !views.borrow_and_update().shell.connected {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let cwd = repo.to_string_lossy().into_owned();
    let changes = |base: Option<&str>| WorkspaceRequest::BranchChanges {
        cwd: cwd.clone(),
        base: base.map(str::to_owned),
    };
    // The first roster picks a session, which drops what Review is reading:
    // ask again if that happened to this one.
    let mut first = None;
    for _ in 0..5 {
        let read = run_view(&controller, changes(None));
        if let Ok(view) = tokio::time::timeout(Duration::from_secs(4), read).await {
            first = Some(view);
            break;
        }
    }
    let view = first.expect("the branch was never answered");
    let slot = &view.workspace.branch_changes;
    assert_eq!(slot.error, None);
    let branch = slot.ready().unwrap();
    let base = branch.base.clone().unwrap();
    assert_eq!((base.name.as_deref(), base.ahead), (Some("main"), 1));
    assert_eq!(branch.branch.as_deref(), Some("wks/fix"));
    let files: Vec<_> = branch
        .files
        .iter()
        .map(|f| (f.letter, f.path.as_str(), f.old_path.as_deref(), f.added))
        .collect();
    assert_eq!(
        files,
        [
            ('R', "new.txt", Some("old.txt"), Some(2)),
            ('?', "notes.md", None, None)
        ]
    );
    assert!(branch.files.iter().all(|f| f.uncommitted));
    for (file, expected) in branch.files.iter().zip([
        ["rename from old.txt", "+committed", "+not yet"],
        ["new file", "+note", "notes.md"],
    ]) {
        let diff = WorkspaceRequest::BranchDiff {
            cwd: cwd.clone(),
            commit: base.commit.clone(),
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            untracked: file.untracked,
        };
        let view = run_view(&controller, diff).await;
        assert_eq!(view.workspace.diff.error, None);
        let text = &view.workspace.diff.ready().unwrap().text;
        for part in expected {
            assert!(text.contains(part), "{part}: {text}");
        }
    }
    // Every base on offer is taken back as it is asked for.
    for choice in &branch.bases {
        let view = run_view(&controller, changes(Some(choice.asked()))).await;
        let slot = &view.workspace.branch_changes;
        assert_eq!(slot.error, None);
        assert_eq!(slot.ready().unwrap().problem, None);
    }
    let view = run_view(&controller, changes(Some("gone"))).await;
    let gone = view.workspace.branch_changes.ready().unwrap();
    assert!(gone.base.is_none() && gone.problem.is_some());

    // Two lines not committed yet: stage the first, discard the second.
    let now = format!("{old}committed\r\nnot yet\nnor this\n");
    std::fs::write(repo.join("new.txt"), &now).unwrap();
    let read = |staged| WorkspaceRequest::Diff {
        cwd: cwd.clone(),
        path: "new.txt".into(),
        old_path: None,
        staged,
        untracked: false,
    };
    let change = |view: &View, action, line: &str| {
        let diff = view.workspace.diff.value.clone().unwrap();
        let at = diff.text.split('\n').position(|l| l == line).unwrap();
        WorkspaceRequest::Git(GitAction::Lines {
            cwd: cwd.clone(),
            path: "new.txt".into(),
            old_path: None,
            action,
            diff,
            lines: vec![at],
        })
    };
    let view = run_view(&controller, read(false)).await;
    let stale = change(&view, LinesAction::Discard, "+nor this");
    let stage = change(&view, LinesAction::Stage, "+not yet");
    let view = run_view(&controller, stage).await;
    assert_eq!(view.workspace.git_action.error, None);
    let view = run_view(&controller, read(true)).await;
    let staged = view.workspace.diff.ready().unwrap().text.clone();
    assert!(staged.contains("\n+not yet\n") && !staged.contains("nor this"));
    // The diff read before that is no longer the file's.
    let view = run_view(&controller, stale).await;
    let refused = view.workspace.git_action.error.clone().unwrap();
    assert!(refused.contains("changed since"), "{refused}");

    let view = run_view(&controller, read(false)).await;
    let discard = change(&view, LinesAction::Discard, "+nor this");
    let view = run_view(&controller, discard).await;
    assert_eq!(view.workspace.git_action.error, None);
    let undo = view.workspace.git_action.ready().unwrap().undo.clone();
    let left = std::fs::read_to_string(repo.join("new.txt")).unwrap();
    assert_eq!(left, now.replace("nor this\n", ""));
    let back = WorkspaceRequest::Git(GitAction::UndoDiscard {
        cwd: cwd.clone(),
        path: "new.txt".into(),
        undo: undo.unwrap(),
    });
    let view = run_view(&controller, back).await;
    assert_eq!(view.workspace.git_action.error, None);
    assert_eq!(std::fs::read_to_string(repo.join("new.txt")).unwrap(), now);
    drop(views);
    drop(controller);
    host.shutdown().await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
