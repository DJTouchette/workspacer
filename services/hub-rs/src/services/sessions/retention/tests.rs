use super::*;
use crate::{
    Hub, Options,
    services::sessions::fleet_hooks::{LineageGuard, TrackedSend},
};
use std::{
    collections::BTreeSet,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

/// The fence of a manager's launches and replacements.
#[derive(Default)]
struct Fence(AtomicBool);

impl ManagerLineage for Fence {
    fn manual_admission(&self, _: &[&str]) -> Result<LineageGuard> {
        ensure!(!self.0.load(Ordering::SeqCst), "a launch is under way");
        Ok(Box::new(()))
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
}

impl Fixture {
    async fn new(config: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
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
        let (gone, fence) = (deleted.clone(), Arc::new(Fence::default()));
        let keeper = Arc::new(Keeper {
            hub: hub.handle(),
            config: Arc::new(Config::open(path.clone())),
            wanted,
            lineage: Some(fence.clone()),
            expire: Arc::new(move |id| {
                let gone = gone.clone();
                Box::pin(async move {
                    if id == "runs" {
                        return Ok(Expired::Runs);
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
        let (calls, answer) = (told.clone(), counts.clone());
        let engine: Ask = Box::new(move |method, path, payload| {
            let reply = match path {
                "/chats/retention/preview" => answer.lock().unwrap().clone(),
                _ => {
                    json!({"policy": {"keep_days": null, "tool_output_days": 90, "backup_to": null},
                    "unconfirmed": false, "held": null, "problem": null, "saved": 9, "work": null})
                }
            };
            let call = (format!("{method} {path}"), payload.unwrap_or_default());
            calls.lock().unwrap().push(call);
            Box::pin(async move { Ok(reply) })
        });
        Self {
            _dir: dir,
            hub,
            path,
            service: Arc::new(Service {
                engine,
                keeper,
                changing: Default::default(),
            }),
            fence,
            needed,
            deleted,
            told,
            counts,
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
    std::fs::write(
        &world.path,
        "chats:\n  keepDays: 30\n  toolOutputDays: 0\n  backupFolder: /backups\n",
    )
    .unwrap();
    assert_eq!(
        host.wish().unwrap(),
        Policy {
            keep_days: Some(30),
            tool_output_days: None,
            backup_to: Some("/backups".into()),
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
    world.fence.0.store(true, Ordering::SeqCst);
    assert!(!host.delete("old").await.unwrap());
    world.fence.0.store(false, Ordering::SeqCst);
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
        [json!({"keep_days": 30, "tool_output_days": null, "backup_to": folder})]
    );
    let stored = Config::open(world.path.clone()).read().unwrap();
    assert_eq!(
        stored["chats"],
        json!({"keepDays": 30, "toolOutputDays": 0, "backupFolder": folder})
    );
    assert_eq!(stored["ui"]["theme"], "dark");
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
