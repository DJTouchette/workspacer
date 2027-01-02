use super::*;
use crate::services::workspace::memory_db::MemoryDb;
use crate::{
    Hub, Options,
    services::{
        fleet::manager_replacements::ReplacementState,
        sessions::fleet_hooks::{LineageGuard, TrackedSend},
    },
};
use std::{collections::BTreeSet, sync::Mutex};

/// The fence of a manager's launches and replacements, as Fleet has it.
struct Fence(Arc<ReplacementState>);

impl ManagerLineage for Fence {
    fn manual_admission(&self, ids: &[&str]) -> Result<LineageGuard> {
        Ok(Box::new(self.0.manual_admission(ids)?))
    }
    fn note_manual_reparent(&self, _: &str, _: &str, _: &[String], _: Value) -> Result<()> {
        unreachable!()
    }
    fn wake_target(&self, _: &str) -> Result<String> {
        unreachable!()
    }
    fn send<'a>(
        &'a self,
        _: &'a EmbeddedClient,
        _: &'a str,
        _: &'a str,
        _: claudemon::session::Delivery,
        _: claudemon::session::MessageSender,
        _: Option<&'a str>,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<TrackedSend>> {
        unreachable!()
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    hub: Hub,
    path: PathBuf,
    service: Arc<Service>,
    fence: Arc<Fence>,
    /// What a source names.
    needed: Arc<Mutex<Result<BTreeSet<String>, String>>>,
    deleted: Arc<Mutex<Vec<String>>>,
    /// What the stand-in engine was told, and what it counts.
    told: Arc<Mutex<Vec<(String, Value)>>>,
    counts: Arc<Mutex<Value>>,
    /// What it says holds now; nothing: it cannot be asked.
    status: Arc<Mutex<Option<Value>>>,
}

impl Fixture {
    async fn new(config: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let path = dir.path().join("config.yaml");
        std::fs::write(&path, config).unwrap();
        let hub = Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        let wanted = Wanted::default();
        let needed = Arc::new(Mutex::new(Ok(BTreeSet::new())));
        let source = needed.clone();
        wanted.add("the tasks", move || {
            source.lock().unwrap().clone().map_err(anyhow::Error::msg)
        });
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let replacements = ReplacementState::open(dir.path().join("replacements.json")).unwrap();
        let (gone, fence) = (deleted.clone(), Arc::new(Fence(replacements.clone())));
        wanted.add("the managers being replaced", move || {
            Ok(replacements.taking_part())
        });
        let keeper = Arc::new(Keeper {
            hub: hub.handle(),
            config: Arc::new(Config::open(path.clone())),
            wanted,
            lineage: Some(fence.clone()),
            expire: Arc::new(move |id, may_go| {
                let gone = gone.clone();
                Box::pin(async move {
                    if id == "runs" || !may_go.await? {
                        return Ok(Expired::Kept);
                    }
                    gone.lock().unwrap().push(id);
                    Ok(Expired::Deleted)
                })
            }),
        });
        let told = Arc::new(Mutex::new(Vec::new()));
        let counts = Arc::new(Mutex::new(
            json!({"chats": 3, "tool_outputs": 5, "saved": 9}),
        ));
        let status = Arc::new(Mutex::new(Some(json!({
            "policy": {"keep_days": null, "tool_output_days": 90, "backup_to": null},
            "unconfirmed": false, "held": null, "problem": null, "saved": 9, "work": null,
        }))));
        let (calls, answer, state) = (told.clone(), counts.clone(), status.clone());
        let engine: Ask = Box::new(move |method, path, payload| {
            let reply = match path {
                "/chats/retention/preview" => Some(answer.lock().unwrap().clone()),
                _ => state.lock().unwrap().clone(),
            };
            let call = (format!("{method} {path}"), payload.unwrap_or_default());
            calls.lock().unwrap().push(call);
            Box::pin(async move { reply.context("the engine is starting") })
        });
        Self {
            _dir: dir,
            hub,
            path,
            service: Arc::new(Service {
                engine,
                keeper,
                changing: Default::default(),
                notes: notes::Notes::new(Some(MemoryDb::at(&data))),
            }),
            fence,
            needed,
            deleted,
            told,
            counts,
            status,
        }
    }

    fn host(&self) -> Asked {
        Asked(Arc::downgrade(&self.service.keeper))
    }

    fn stored(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }
}

fn keeping(keep_days: u32, tool_output_days: u32, folder: &str) -> Keeping {
    chosen(keep_days, tool_output_days, folder.into()).unwrap()
}

#[tokio::test]
async fn the_settings_are_read_as_they_are_now_and_a_broken_file_pauses_everything() {
    let world = Fixture::new("ui: {}\n").await;
    let host = world.host();
    assert_eq!(host.wish().unwrap(), Policy::default());
    let folder = if cfg!(windows) {
        r"C:\backups"
    } else {
        "/backups"
    };
    std::fs::write(
        &world.path,
        format!("chats:\n  keepDays: 30\n  toolOutputDays: 0\n  backupFolder: {folder}\n"),
    )
    .unwrap();
    assert_eq!(
        host.wish().unwrap(),
        Policy {
            keep_days: Some(30),
            tool_output_days: None,
            backup_to: Some(folder.into()),
        }
    );
    for broken in ["", "chats: [\n", "chats:\n  keepDays: soon\n"] {
        std::fs::write(&world.path, broken).unwrap();
        host.wish().expect_err(broken);
        // Nothing goes, whatever the engine last heard.
        host.delete("old").await.expect_err(broken);
    }
    // The state is still told, with why nothing is removed.
    let state = world.service.state().await.unwrap();
    assert_eq!(
        (&state["keepDays"], &state["toolOutputDays"]),
        (&json!(0), &json!(90))
    );
    assert_eq!(state["summary"][0]["tone"], "error");
    std::fs::remove_file(&world.path).unwrap();
    host.wish().expect_err("gone");
    assert!(world.deleted.lock().unwrap().is_empty());
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn an_old_chat_goes_only_while_nobody_needs_its_session() {
    let world = Fixture::new("chats:\n  keepDays: 30\n").await;
    let host = world.host();
    let wanted = &world.service.keeper.wanted;

    *world.needed.lock().unwrap() = Ok(["needed".to_owned()].into());
    assert!(!host.delete("needed").await.unwrap());
    let held = wanted.holds.hold(&["old"]).unwrap();
    assert!(!host.delete("old").await.unwrap());
    drop(held);
    let launch = world.fence.0.admit(&["old"]).unwrap();
    assert!(!host.delete("old").await.unwrap());
    drop(launch);
    assert!(!host.delete("runs").await.unwrap());
    // One store that cannot be read keeps every chat.
    *world.needed.lock().unwrap() = Err("disk full".into());
    let error = host.delete("old").await.unwrap_err();
    assert!(format!("{error:#}").contains("disk full"), "{error:#}");
    assert!(host.wanted().await.is_err());
    *world.needed.lock().unwrap() = Ok(BTreeSet::new());
    // The user chose otherwise since the engine last asked.
    std::fs::write(&world.path, "chats:\n  keepDays: 0\n").unwrap();
    assert!(!host.delete("old").await.unwrap());
    assert!(world.deleted.lock().unwrap().is_empty());

    std::fs::write(&world.path, "chats:\n  keepDays: 31\n").unwrap();
    assert!(host.delete("old").await.unwrap());
    assert_eq!(*world.deleted.lock().unwrap(), ["old"]);
    // And it can be taken up again after.
    wanted.holds.hold(&["old"]).unwrap();
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn a_shorter_time_is_saved_only_when_no_more_goes_than_the_user_was_shown() {
    let world = Fixture::new("ui:\n  theme: dark\n").await;
    let before = world.stored();
    let service = &world.service;
    let shown = service.preview(&keeping(30, 60, "")).await.unwrap();
    assert_eq!(shown, json!({"chats": 3, "toolOutputs": 5, "saved": 9}));
    for (chats, outputs) in [(2, 5), (3, 4), (0, 0)] {
        let refused = service
            .change(keeping(30, 60, ""), chats, outputs)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("3 chats and the tool output in 5 more")
                && refused.contains("Nothing was changed"),
            "{refused}"
        );
    }
    // Nor for a folder that is not there, or an answer that says nothing.
    let gone = world.path.with_file_name("gone");
    let gone = keeping(30, 60, gone.to_str().unwrap());
    assert!(service.change(gone, 3, 5).await.is_err());
    *world.counts.lock().unwrap() = json!({});
    assert!(service.change(keeping(30, 60, ""), 3, 5).await.is_err());
    assert_eq!(world.stored(), before);
    let agreed = || {
        let told = world.told.lock().unwrap();
        let agreed = told.iter().filter(|call| call.0 == "POST /chats/retention");
        agreed.map(|call| call.1.clone()).collect::<Vec<_>>()
    };
    assert!(agreed().is_empty());

    *world.counts.lock().unwrap() = json!({"chats": 2, "tool_outputs": 5, "saved": 9});
    let folder = world.path.parent().unwrap().to_str().unwrap().to_owned();
    let reply = service.change(keeping(30, 0, &folder), 3, 5).await.unwrap();
    assert_eq!(reply["keepDays"], 30);
    assert_eq!(
        agreed(),
        [
            json!({"keep_days": 30, "tool_output_days": null, "backup_to": folder, "confirmed": true})
        ]
    );
    let stored = Config::open(world.path.clone()).read().unwrap();
    assert_eq!(
        stored["chats"],
        json!({"keepDays": 30, "toolOutputDays": 0, "backupFolder": folder})
    );
    assert_eq!(stored["ui"]["theme"], "dark");
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn keeping_more_needs_no_count_and_what_was_held_back_does() {
    let world = Fixture::new("ui: {}\n").await;
    let service = &world.service;
    // The engine refuses to count while it brings earlier chats in.
    *world.counts.lock().unwrap() = json!({});
    let status = |keep: u32, output: u32, folder: Option<&str>, held: Value| {
        json!({"policy": {"keep_days": keep, "tool_output_days": output, "backup_to": folder},
            "held": held})
    };
    let now = |status: Value| *world.status.lock().unwrap() = Some(status);
    let folder = world.path.parent().unwrap().to_str().unwrap();
    now(status(30, 90, Some(folder), Value::Null));
    for more in [
        keeping(30, 90, folder),
        keeping(31, 0, folder),
        keeping(0, 90, ""),
    ] {
        service.change(more, 0, 0).await.unwrap();
    }
    for less in [
        keeping(29, 90, folder),
        keeping(0, 89, folder),
        // Without the backup.
        keeping(60, 90, ""),
    ] {
        service.change(less, 0, 0).await.unwrap_err();
    }
    now(status(30, 90, None, json!({"chats": 7, "tool_outputs": 0})));
    let confirmed = service.change(keeping(30, 90, ""), 0, 0).await;
    confirmed.unwrap_err();
    world.hub.shutdown().unwrap();
}

#[tokio::test]
async fn the_state_has_its_days_whatever_cannot_be_read() {
    let world = Fixture::new("chats:\n  keepDays: 30\n").await;
    let days = |state: &Value| (state["keepDays"].as_u64(), state["toolOutputDays"].as_u64());
    *world.status.lock().unwrap() = None;
    let state = world.service.state().await.unwrap();
    assert_eq!(days(&state), (Some(30), Some(90)));
    let told = state["summary"][0]["text"].as_str().unwrap();
    assert!(told.ends_with("the engine is starting"), "{told}");
    std::fs::write(&world.path, "chats: [\n").unwrap();
    let state = world.service.state().await.unwrap();
    assert_eq!(days(&state), (Some(0), Some(90)));
    assert_eq!(state["summary"].as_array().unwrap().len(), 1);
    world.hub.shutdown().unwrap();
}

/// `config.save` answers as if it had, then: the engine must not hear of it.
#[tokio::test]
async fn what_could_not_be_saved_is_not_agreed_to() {
    let world = Fixture::new("ui: [broken\n").await;
    let refused = world.service.change(keeping(30, 90, ""), 9, 9).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("could not be saved"), "{refused}");
    assert_eq!(world.stored(), "ui: [broken\n");
    let told = world.told.lock().unwrap();
    assert!(told.iter().all(|call| call.0 != "POST /chats/retention"));
    world.hub.shutdown().unwrap();
}

#[test]
fn a_refusal_of_the_engine_is_told_in_its_words() {
    let told = |said: &'static str| reason(&anyhow::anyhow!(said)).to_string();
    let why = "Earlier chats are still being imported: try again.";
    assert_eq!(
        told("daemon returned 409 Conflict: Earlier chats are still being imported: try again."),
        why
    );
    assert_eq!(told("the engine stopped"), "the engine stopped");
}

#[test]
fn only_the_owner_in_person_may() {
    let owner = || Caller {
        call_id: 1,
        activity_seq: 1,
        connection_id: 1,
        scope: "operator".into(),
        authenticated_host: true,
        trusted: true,
        federated: false,
        plugin_id: String::new(),
        token_id: String::new(),
        relay_scope: None,
        decider: None,
        shows_browsers: false,
        hub_service: false,
    };
    in_person(&owner()).unwrap();
    for other in [
        Caller {
            authenticated_host: false,
            ..owner()
        },
        Caller {
            federated: true,
            ..owner()
        },
        Caller {
            hub_service: true,
            ..owner()
        },
        Caller {
            plugin_id: "a-plugin".into(),
            ..owner()
        },
    ] {
        in_person(&other).unwrap_err();
    }
}
