use super::*;
use std::sync::atomic::{AtomicI64, AtomicUsize};

/// A store over `root` whose settings the test holds, and how often it
/// announced a change.
struct Fixture {
    store: Arc<Store>,
    on: Arc<AtomicBool>,
    days: Arc<AtomicI64>,
    announced: Arc<AtomicUsize>,
}
fn open(data: &Path, limits: Limits) -> Fixture {
    let on = Arc::new(AtomicBool::new(true));
    let days = Arc::new(AtomicI64::new(7));
    let announced = Arc::new(AtomicUsize::new(0));
    let (live_on, live_days, count) = (on.clone(), days.clone(), announced.clone());
    let store = Store::start(
        data.join(FOLDER),
        limits,
        move || Settings {
            on: live_on.load(Ordering::SeqCst),
            keep_days: live_days.load(Ordering::SeqCst),
        },
        move || {
            count.fetch_add(1, Ordering::SeqCst);
            true
        },
    );
    Fixture {
        store,
        on,
        days,
        announced,
    }
}
impl Fixture {
    fn begin(&self) -> Recorder {
        self.store
            .begin("s1", "Fix login", "http://localhost:3000/")
            .unwrap()
    }
    /// Waits until everything sent so far is done.
    fn sync(&self) {
        let (reply, done) = mpsc::channel();
        assert!(self.store.send(Message::Sync(reply)));
        done.recv().unwrap();
    }
    fn rows(&self) -> Vec<Value> {
        self.sync();
        let list = self.store.list(None).unwrap();
        list["recordings"].as_array().unwrap().clone()
    }
    /// One finished recording with the given frames, written at once.
    fn record(&self, frames: &[&[u8]]) -> String {
        let run = self.begin();
        for bytes in frames {
            run.frame(Arc::from(*bytes), 800, 600);
            self.sync();
        }
        let id = run.id().to_owned();
        run.finish();
        self.sync();
        id
    }
}
/// No throttle, so a test decides which frames are written.
fn unthrottled() -> Limits {
    Limits {
        interval: Duration::ZERO,
        ..Limits::default()
    }
}
fn step(label: &str) -> Step {
    Step {
        kind: "click".into(),
        label: label.into(),
        url: "http://localhost:3000/login".into(),
        at: Some((10., 20.5)),
    }
}
fn pictures(page: &Value) -> Vec<Vec<u8>> {
    page["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| BASE64.decode(frame["data"].as_str().unwrap()).unwrap())
        .collect()
}
fn delete(store: &Store, ids: Option<Vec<String>>) -> (usize, u64) {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(store.delete(ids))
        .unwrap()
}
/// A finished recording as an earlier hub left it.
fn past(data: &Path, id: char, days_ago: i64, size: usize) -> String {
    let id = id.to_string().repeat(32);
    let folder = data.join(FOLDER).join(&id);
    fs::create_dir_all(&folder).unwrap();
    let at = chrono::Utc::now().timestamp_millis() - days_ago * DAY_MS - 1000;
    fs::write(
        folder.join(META),
        json!({"sessionId":"old","title":"","url":"","startedAt":at,"endedAt":at + 500})
            .to_string(),
    )
    .unwrap();
    fs::write(folder.join(FRAMES), vec![7; size]).unwrap();
    fs::write(
        folder.join(INDEX),
        json!({"t":"frame","at":0,"width":8,"height":6,"offset":0,"len":size}).to_string() + "\n",
    )
    .unwrap();
    id
}

#[test]
fn a_run_is_listed_and_played_back() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    let run = fixture.begin();
    assert!(fixture.rows().is_empty(), "nothing is kept yet");
    run.step(step("Click \"Sign in\""));
    run.frame(Arc::from(&b"one"[..]), 800, 600);
    let rows = fixture.rows();
    assert_eq!(rows[0]["id"], run.id());
    assert_eq!(rows[0]["sessionId"], "s1");
    assert_eq!(rows[0]["title"], "Fix login");
    assert_eq!(
        (&rows[0]["frames"], &rows[0]["steps"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(
        (&rows[0]["width"], &rows[0]["height"]),
        (&json!(800), &json!(600))
    );
    assert!(rows[0].get("endedAt").is_none(), "{rows:?}");
    // It plays while it is written.
    let page = fixture.store.page(run.id(), 0, PAGE_DEFAULT).unwrap();
    assert_eq!(pictures(&page), [b"one"]);
    assert_eq!(page["steps"][0]["label"], "Click \"Sign in\"");
    assert_eq!(page["steps"][0]["x"], 10.);
    assert_eq!(page["steps"][0]["y"], 20.5);
    let id = run.id().to_owned();
    run.finish();
    let rows = fixture.rows();
    // It ends with the last thing in it, however much later it is closed.
    let at = |list: &str| page[list][0]["at"].as_i64().unwrap();
    assert_eq!(
        rows[0]["endedAt"].as_i64().unwrap() - rows[0]["startedAt"].as_i64().unwrap(),
        at("frames").max(at("steps"))
    );
    let bytes = rows[0]["bytes"].as_u64().unwrap();
    let folder = data.path().join(FOLDER).join(&id);
    let on_disk = fs::metadata(folder.join(FRAMES)).unwrap().len()
        + fs::metadata(folder.join(INDEX)).unwrap().len();
    assert_eq!(bytes, on_disk);
    // Start and end; the sync above may have come before the first.
    fixture.sync();
    assert!(fixture.announced.load(Ordering::SeqCst) >= 2);
    let list = fixture.store.list(Some("another")).unwrap();
    assert_eq!(list["recordings"], json!([]));
    assert_eq!(
        (&list["bytes"], &list["keepDays"], &list["on"]),
        (&json!(bytes), &json!(7), &json!(true))
    );
}

#[test]
fn a_burst_is_thinned_and_its_last_frame_is_kept() {
    let data = tempfile::tempdir().unwrap();
    let interval = Duration::from_millis(400);
    let fixture = open(
        data.path(),
        Limits {
            interval,
            ..Limits::default()
        },
    );
    let run = fixture.begin();
    run.frame(Arc::from(&[0][..]), 8, 6);
    fixture.sync();
    fixture.sync();
    for n in 1..=50 {
        run.frame(Arc::from(&[n][..]), 8, 6);
    }
    // Nothing more comes: the page went still. The last is written anyway.
    std::thread::sleep(interval * 2);
    let page = fixture.store.page(run.id(), 0, PAGE_DEFAULT).unwrap();
    assert_eq!(pictures(&page), [[0], [50]]);
    // And one that waits when the run ends is written then.
    run.frame(Arc::from(&[51][..]), 8, 6);
    fixture.sync();
    run.frame(Arc::from(&[52][..]), 8, 6);
    let id = run.id().to_owned();
    run.finish();
    fixture.sync();
    let kept = pictures(&fixture.store.page(&id, 0, PAGE_DEFAULT).unwrap());
    assert_eq!(kept.last().unwrap(), &[52], "{kept:?}");
}

#[test]
fn the_same_picture_again_is_one_frame_and_every_step_is_kept() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    let run = fixture.begin();
    for (bytes, width) in [(b"a", 8), (b"a", 8), (b"a", 9), (b"b", 9), (b"a", 9)] {
        run.frame(Arc::from(&bytes[..]), width, 6);
        fixture.sync();
        fixture.sync();
    }
    for n in 0..2000 {
        run.step(step(&n.to_string()));
    }
    let id = run.id().to_owned();
    drop(run);
    fixture.sync();
    let page = fixture.store.page(&id, 0, PAGE_DEFAULT).unwrap();
    assert_eq!(pictures(&page), [b"a", b"a", b"b", b"a"]);
    let labels: Vec<_> = page["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels.len(), 2000);
    assert_eq!((labels[0], labels[1999]), ("0", "1999"));
}

#[test]
fn an_empty_run_leaves_nothing() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    fixture.begin().finish();
    fixture.sync();
    assert!(fixture.rows().is_empty());
    assert_eq!(fs::read_dir(data.path().join(FOLDER)).unwrap().count(), 0);
    assert_eq!(fixture.announced.load(Ordering::SeqCst), 0);
}

#[test]
fn pages_hold_every_frame_once_and_the_first_every_step() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    let run = fixture.begin();
    run.step(step("before"));
    for n in 0..10_u8 {
        run.frame(Arc::from(vec![n; 300]), 8, 6);
        fixture.sync();
        fixture.sync();
        std::thread::sleep(Duration::from_millis(2));
        run.step(step(&n.to_string()));
        std::thread::sleep(Duration::from_millis(2));
    }
    let id = run.id().to_owned();
    run.finish();
    fixture.sync();
    // 300 bytes are 400 in base64: two fit in 999, and one always comes.
    for (max, size) in [(999, 2), (1, 1), (0, 1), (PAGE_MAX, 10)] {
        let (mut from, mut frames, mut steps) = (0, Vec::new(), Vec::new());
        loop {
            let page = fixture.store.page(&id, from, max).unwrap();
            assert_eq!(page["steps"] == json!([]), from > 0);
            assert_eq!(page["frames"].as_array().unwrap().len(), size);
            frames.extend(pictures(&page));
            steps.extend(
                page["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["label"].as_str().unwrap().to_owned()),
            );
            match page["next"].as_u64() {
                Some(next) => from = next as usize,
                None => break,
            }
        }
        assert_eq!(
            frames.iter().map(|f| f[0]).collect::<Vec<_>>(),
            (0..10).collect::<Vec<_>>()
        );
        assert_eq!(steps.join(" "), "before 0 1 2 3 4 5 6 7 8 9", "{max}");
    }
    let past = fixture.store.page(&id, 10, PAGE_MAX).unwrap();
    assert_eq!((&past["frames"], &past["steps"]), (&json!([]), &json!([])));
    assert!(past.get("next").is_none());
}

#[test]
fn a_recording_cut_off_by_a_kill_plays_up_to_there_and_is_closed() {
    let data = tempfile::tempdir().unwrap();
    let id = past(data.path(), 'a', 0, 5);
    let folder = data.path().join(FOLDER).join(&id);
    let started = chrono::Utc::now().timestamp_millis() - 60_000;
    fs::write(
        folder.join(META),
        json!({"sessionId":"s1","title":"","url":"","startedAt":started}).to_string(),
    )
    .unwrap();
    let mut index = Vec::new();
    for line in [
        json!({"t":"frame","at":10,"width":8,"height":6,"offset":0,"len":3}),
        json!({"t":"step","at":1500,"kind":"open","label":"é","url":"http://localhost/"}),
        // Its bytes never reached the disk whole.
        json!({"t":"frame","at":2000,"width":8,"height":6,"offset":3,"len":99}),
        // Nor a length nobody could have written.
        json!({"t":"frame","at":2000,"width":8,"height":6,"offset":u64::MAX,"len":2}),
    ] {
        index.extend(line.to_string().bytes().chain([b'\n']));
    }
    // Cut inside a character.
    index.extend(b"{\"t\":\"step\",\"at\":9000,\"kind\":\"\xc3");
    fs::write(folder.join(INDEX), &index).unwrap();
    let fixture = open(data.path(), unthrottled());
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["endedAt"], started + 1500);
    assert_eq!(rows[0]["url"], "http://localhost/");
    assert_eq!(
        (&rows[0]["frames"], &rows[0]["steps"]),
        (&json!(1), &json!(1))
    );
    let page = fixture.store.page(&id, 0, PAGE_DEFAULT).unwrap();
    assert_eq!(pictures(&page), [[7, 7, 7]]);
    assert_eq!(page["steps"][0]["label"], "é");
    // Closed on the disk too.
    let meta: Value = serde_json::from_slice(&fs::read(folder.join(META)).unwrap()).unwrap();
    assert_eq!(meta["endedAt"], started + 1500);
    drop(fixture);
    // What a kill left before anything was kept goes away.
    let bare = data.path().join(FOLDER).join("b".repeat(32));
    fs::create_dir(&bare).unwrap();
    let empty = data.path().join(FOLDER).join(past(data.path(), 'c', 0, 3));
    fs::write(empty.join(INDEX), "{\"t\":").unwrap();
    let fixture = open(data.path(), unthrottled());
    assert_eq!(fixture.rows().len(), 1);
    assert!(!bare.exists() && !empty.exists());
}

#[test]
fn a_dropped_store_ends_what_it_was_writing() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(
        data.path(),
        Limits {
            interval: Duration::from_secs(60),
            ..Limits::default()
        },
    );
    let run = fixture.begin();
    let id = run.id().to_owned();
    run.frame(Arc::from(&b"one"[..]), 8, 6);
    fixture.sync();
    run.frame(Arc::from(&b"two"[..]), 8, 6);
    drop(run);
    drop(fixture);
    let meta = data.path().join(FOLDER).join(&id).join(META);
    for _ in 0..200 {
        if fs::read_to_string(&meta).is_ok_and(|text| text.contains("endedAt")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let fixture = open(data.path(), unthrottled());
    let kept = pictures(&fixture.store.page(&id, 0, PAGE_DEFAULT).unwrap());
    assert_eq!(kept.last().unwrap(), b"two");
}

#[test]
fn retention_goes_by_age_and_then_oldest_first() {
    let data = tempfile::tempdir().unwrap();
    let ids: Vec<_> = [('a', 9), ('b', 6), ('c', 5), ('d', 1)]
        .into_iter()
        .map(|(id, days)| past(data.path(), id, days, 1000))
        .collect();
    let limits = Limits {
        total: 2700,
        ..unthrottled()
    };
    let fixture = open(data.path(), limits);
    let kept = |fixture: &Fixture| -> Vec<String> {
        fixture
            .rows()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };
    // a is too old, and b the oldest of three where two fit; newest first.
    assert_eq!(kept(&fixture), [ids[3].clone(), ids[2].clone()]);
    assert!(!data.path().join(FOLDER).join(&ids[1]).exists());
    // A new one makes room while it is written, and is never the one to go.
    let run = fixture.begin();
    run.frame(Arc::from(vec![1; 1200]), 8, 6);
    assert_eq!(kept(&fixture), [run.id().to_owned(), ids[3].clone()]);
    run.frame(Arc::from(vec![2; 1200]), 8, 6);
    assert_eq!(kept(&fixture), [run.id().to_owned()]);
    run.frame(Arc::from(vec![3; 1200]), 8, 6);
    fixture.sync();
    assert_eq!(fixture.rows()[0]["frames"], 2, "a third would not fit");
    // Fewer days apply at once.
    drop(run);
    assert_eq!(kept(&fixture).len(), 1, "ending costs it nothing");
    let old = past(data.path(), 'e', 3, 10);
    drop(fixture);
    let fixture = open(data.path(), unthrottled());
    assert!(kept(&fixture).contains(&old));
    fixture.days.store(2, Ordering::SeqCst);
    fixture.store.send(Message::Settings);
    assert!(!kept(&fixture).contains(&old));
    assert_eq!(kept(&fixture).len(), 1);
}

#[test]
fn a_full_recording_takes_steps_but_no_more_frames() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(
        data.path(),
        Limits {
            each: 2000,
            ..unthrottled()
        },
    );
    let run = fixture.begin();
    for n in 0..5 {
        run.frame(Arc::from(vec![n; 800]), 8, 6);
        fixture.sync();
        fixture.sync();
    }
    run.step(step("after"));
    let rows = fixture.rows();
    assert_eq!(
        (&rows[0]["frames"], &rows[0]["steps"]),
        (&json!(2), &json!(1))
    );
}

#[test]
fn deleting_the_one_being_written_ends_it_first() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    let other = fixture.record(&[b"other"]);
    let run = fixture.begin();
    run.frame(Arc::from(&b"one"[..]), 8, 6);
    fixture.sync();
    let (deleted, bytes) = delete(&fixture.store, Some(vec![run.id().into(), "f".repeat(32)]));
    assert_eq!(deleted, 1);
    assert!(bytes > 3);
    assert!(run.ended());
    run.frame(Arc::from(&b"two"[..]), 8, 6);
    run.step(step("late"));
    let id = run.id().to_owned();
    run.finish();
    let rows = fixture.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], other);
    assert!(!data.path().join(FOLDER).join(&id).exists());
    assert!(fixture.store.page(&id, 0, 1).is_err());
    // All of them, with one that has kept nothing yet.
    let run = fixture.begin();
    assert_eq!(delete(&fixture.store, None).0, 1);
    assert!(run.ended());
    assert_eq!(fs::read_dir(data.path().join(FOLDER)).unwrap().count(), 0);
}

#[test]
fn an_id_that_is_a_path_reaches_nothing() {
    let data = tempfile::tempdir().unwrap();
    let outside = data.path().join("x");
    fs::create_dir(&outside).unwrap();
    for file in [META, FRAMES, INDEX] {
        fs::write(outside.join(file), "{}").unwrap();
    }
    let fixture = open(data.path(), unthrottled());
    let id = fixture.record(&[b"one"]);
    let absolute = outside.to_string_lossy().into_owned();
    for forged in [
        "../x",
        "",
        ".",
        "..",
        &absolute,
        &format!("{id}/../../x"),
        &id.to_uppercase(),
    ] {
        if forged == id {
            continue;
        }
        let error = fixture.store.page(forged, 0, 1).unwrap_err().to_string();
        assert!(error.contains("no such recording"), "{forged}: {error}");
        assert_eq!(
            delete(&fixture.store, Some(vec![forged.into()])),
            (0, 0),
            "{forged}"
        );
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 3);
    assert_eq!(fixture.rows().len(), 1);
}

#[cfg(unix)]
#[test]
fn files_are_the_owners_alone_and_links_are_not_followed() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join(FOLDER);
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    let outside = data.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept"), "x").unwrap();
    // A link with an id's name is not a recording.
    symlink(&outside, root.join("9".repeat(32))).unwrap();
    let fixture = open(data.path(), unthrottled());
    let id = fixture.record(&[b"one"]);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&root.join(&id)), 0o700);
    let mut files = 0;
    for file in fs::read_dir(root.join(&id)).unwrap() {
        assert_eq!(mode(&file.unwrap().path()), 0o600);
        files += 1;
    }
    assert_eq!(files, 3);
    assert_eq!(fixture.rows().len(), 1);
    // One inside a recording goes, what it names stays.
    symlink(&outside, root.join(&id).join("link")).unwrap();
    assert_eq!(delete(&fixture.store, None).0, 1);
    assert!(!root.join(&id).exists());
    // And one put in a recording's place.
    let id = fixture.record(&[b"two"]);
    fs::remove_dir_all(root.join(&id)).unwrap();
    symlink(&outside, root.join(&id)).unwrap();
    assert_eq!(delete(&fixture.store, Some(vec![id.clone()])).0, 1);
    assert!(fs::symlink_metadata(root.join(&id)).is_err());
    // Nor does a picture come from elsewhere.
    let id = fixture.record(&[b"three"]);
    fs::remove_file(root.join(&id).join(FRAMES)).unwrap();
    symlink(outside.join("kept"), root.join(&id).join(FRAMES)).unwrap();
    let page = fixture.store.page(&id, 0, PAGE_DEFAULT).unwrap();
    assert_eq!(page["frames"], json!([]));
    assert_eq!(fs::read_to_string(outside.join("kept")).unwrap(), "x");
}

#[test]
fn switched_off_nothing_is_recorded_and_a_run_ends() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    let run = fixture.begin();
    run.step(step("before"));
    fixture.on.store(false, Ordering::SeqCst);
    fixture.store.send(Message::Settings);
    fixture.sync();
    assert!(run.ended());
    assert!(fixture.store.begin("s1", "", "").is_none());
    let list = fixture.store.list(None).unwrap();
    assert_eq!(list["on"], false);
    assert_eq!(
        list["recordings"].as_array().unwrap().len(),
        1,
        "what was kept stays"
    );
}

#[test]
fn a_folder_that_cannot_be_written_is_no_recording_until_it_can() {
    let data = tempfile::tempdir().unwrap();
    // A file is in the way: works as root too, unlike permissions.
    fs::write(data.path().join(FOLDER), "").unwrap();
    let fixture = open(data.path(), unthrottled());
    fixture.sync();
    assert!(fixture.store.begin("s1", "", "").is_none());
    assert_eq!(fixture.store.list(None).unwrap()["recordings"], json!([]));
    // The look that asked for finds the file still in the way.
    fixture.sync();
    fs::remove_file(data.path().join(FOLDER)).unwrap();
    assert!(
        fixture.store.begin("s1", "", "").is_none(),
        "it asks for another look"
    );
    fixture.sync();
    fixture.record(&[b"one"]);
    assert_eq!(fixture.rows().len(), 1);
}

#[test]
fn settings_read_with_their_bounds() {
    let read = |browser: Value| {
        let settings = settings(&json!({"browser": browser}));
        (settings.on, settings.keep_days)
    };
    assert_eq!(read(Value::Null), (true, 7));
    assert_eq!(
        read(json!({"record": true, "keepRecordingsDays": 90})),
        (true, 90)
    );
    assert_eq!(
        read(json!({"record": false, "keepRecordingsDays": 0})),
        (false, 1)
    );
    assert_eq!(
        read(json!({"record": "off", "keepRecordingsDays": 500})),
        (false, 90)
    );
    assert_eq!(read(json!({"keepRecordingsDays": "x"})), (true, 7));
}

/// The three methods over the bus, on a hub with its own folders.
#[tokio::test]
async fn the_owner_lists_plays_and_deletes_over_the_bus() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let id = past(&data, 'a', 1, 3);
    let mut options = crate::Options::default();
    options.config_dir = Some(root.path().join("config"));
    options.data_dir = Some(data.clone());
    let hub = crate::Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let client = crate::client::Client::connect(&hub.handle()).await.unwrap();
    let list = client
        .call(methods::BROWSER_RECORDINGS, json!({}))
        .await
        .unwrap();
    assert_eq!(list["recordings"][0]["id"], id);
    assert_eq!((&list["on"], &list["keepDays"]), (&json!(true), &json!(7)));
    let page = client
        .call(methods::BROWSER_RECORDING, json!({"id": id}))
        .await
        .unwrap();
    assert_eq!(pictures(&page), [[7, 7, 7]]);
    for wrong in [
        json!({}),
        json!({"all": "yes"}),
        json!({"all": false}),
        json!({"ids": [id], "all": true}),
    ] {
        assert!(
            client
                .call(methods::BROWSER_DELETE_RECORDINGS, wrong.clone())
                .await
                .is_err(),
            "{wrong}"
        );
    }
    let mut events = hub.handle().connect().await.unwrap();
    events
        .send(crate::protocol::Frame {
            op: "subscribe".into(),
            topics: vec!["browser.*".into()],
            ..Default::default()
        })
        .unwrap();
    let gone = client
        .call(methods::BROWSER_DELETE_RECORDINGS, json!({"ids": [id]}))
        .await
        .unwrap();
    assert_eq!(gone["deleted"], 1);
    tokio::time::timeout(Duration::from_secs(10), async {
        while events
            .recv()
            .await
            .unwrap()
            .event
            .is_none_or(|event| event.topic != events::BROWSER_RECORDINGS_CHANGED)
        {}
    })
    .await
    .expect("the change is announced");
    hub.shutdown().unwrap();
}

#[test]
fn steps_are_bounded_in_size_and_number() {
    let data = tempfile::tempdir().unwrap();
    let fixture = open(data.path(), unthrottled());
    let run = fixture.begin();
    for _ in 0..STEPS + 10 {
        run.step(Step {
            url: "u".repeat(9000),
            ..step(&"é".repeat(9000))
        });
    }
    fixture.sync();
    let page = fixture.store.page(run.id(), 0, PAGE_DEFAULT).unwrap();
    let steps = page["steps"].as_array().unwrap();
    assert_eq!(steps.len(), STEPS);
    assert_eq!(page["recording"]["steps"], STEPS);
    assert_eq!(steps[0]["label"].as_str().unwrap().chars().count(), LINE);
    assert_eq!(steps[0]["url"].as_str().unwrap().len(), URL);
    assert!(page.to_string().len() < 8 << 20);
}
