//! How long chats are kept, with an engine that is killed at any moment of it,
//! and with every provider's agent. `WKS_CHATS`, `WKS_CHAT_KB` and `WKS_KILLS`
//! make it bigger: 2000 chats of 512 KB are 1 GB.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};

use rusqlite::{params, Connection, OpenFlags};

use super::*;

const DAY: i64 = 24 * 60 * 60;

fn size_of(name: &str, usual: usize) -> usize {
    let given = std::env::var(name).ok();
    given.map_or(usual, |given| given.parse().unwrap())
}

fn now() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_secs() as i64
}

fn open(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.busy_timeout(Duration::from_secs(20)).unwrap();
    conn
}

fn chats(home: &Path) -> Connection {
    open(&home.join("data/chats.db"))
}

/// Make everything that `home` has of `id` (or of all) so many days old.
fn set_back(home: &Path, id: &str, days: i64) {
    let at = now() - days * DAY;
    let chats = chats(home);
    let set = "UPDATE chats SET created_at = ?2, updated_at = ?2 WHERE session_id LIKE ?1";
    chats.execute(set, params![id, at * 1000]).unwrap();
    let set = "UPDATE sessions SET created_at = ?2, last_event_at = ?2 WHERE id LIKE ?1";
    let state = open(&home.join("data/state.db"));
    state.execute(set, params![id, at]).unwrap();
}

/// Have all that the agents' own files say in the chats of `home`, which is
/// more when one was killed, and make everything so many days old.
async fn age(home: &Path, shim: &Path, days: i64) {
    let asks = json!({"keep_days": 1, "tool_output_days": null, "backup_to": null});
    let is_known = async |engine: &Engine| {
        let asked = engine.post("/chats/retention/preview", asks.clone());
        asked.await.0
    };
    // Who was there a moment ago is not looked at, so once more as an old one.
    for _ in 0..2 {
        let engine = Engine::start(home, shim).await;
        assert!(engine.post("/chats/import", json!({})).await.0);
        (engine.until("the chats are up to their files", is_known)).await;
        engine.kill();
        set_back(home, "%", days);
    }
    // The next backup is one of another day.
    let yesterday = "UPDATE retention SET value = '0' WHERE key = 'backed_up_at'";
    chats(home).execute(yesterday, []).unwrap();
}

impl Engine {
    async fn keep(&self, days: Option<u32>, output: Option<u32>, backup_to: Option<&Path>) {
        let policy = json!({
            "keep_days": days, "tool_output_days": output, "backup_to": backup_to,
        });
        // Else it waits for a start to be over.
        assert!(self.post("/chats/import", json!({})).await.0);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (ok, said) = self.post("/chats/retention", policy.clone()).await;
            if ok {
                break;
            }
            // Until then nobody knows how much it is.
            assert!(said.contains("still being imported"), "{said}");
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn kept(&self) -> Value {
        self.get("/chats/retention").await
    }

    /// Nothing is being done, and nothing is wrong.
    async fn has_done(&self, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(900);
        loop {
            let kept = self.kept().await;
            assert!(kept["problem"].is_null(), "{kept}");
            if kept["work"].is_null() && done() {
                return;
            }
            assert!(Instant::now() < deadline, "{kept}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

// ── Every agent ──────────────────────────────────────────────────────────

/// Whether what a tool put out in turn `n` is still there.
fn has_output(home: &Path, n: usize) -> bool {
    let of = "SELECT 1 FROM items WHERE kind IN ('tool_result', 'command_output')
                AND instr(body, ?1)";
    let chats = chats(home);
    let mut found = chats.prepare(of).unwrap();
    found.exists([format!("out-{n}")]).unwrap()
}

fn said_of(home: &Path) -> Vec<String> {
    let chats = chats(home);
    let of = "SELECT json_extract(body, '$.text') FROM items
               WHERE kind IN ('user_message', 'assistant_text') ORDER BY chat, id";
    let mut found = chats.prepare(of).unwrap();
    let rows = found.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// Cut, and then read again in every way there is; at last deleted for its age.
async fn old_output_stays_away(agent: Agent) {
    let Some((shim, tmp)) = agents() else { return };
    let (shim, home) = (shim.as_path(), tmp.path());
    let engine = Engine::start(home, shim).await;
    engine.launch(agent, home, false, "please 1").await;
    let whole = turn_of(agent, 1);
    comes_to(&engine, &whole).await;
    engine.stop().await;
    // It is written a moment after it is shown.
    (engine.until("it is saved", async |_| has_output(home, 1))).await;
    engine.kill();
    age(home, shim, 100).await;

    let engine = Engine::start(home, shim).await;
    engine.keep(None, Some(89), None).await;
    engine.has_done(|| !has_output(home, 1)).await;
    let mut said: Vec<String> = (whole.iter())
        .filter(|item| !item.0.starts_with("tool"))
        .map(|item| item.1.clone())
        .collect();
    assert_eq!(said_of(home), said);
    // A client sees that it is gone.
    let chat = engine.chat().await;
    assert_eq!(chat.len(), whole.len(), "{:#?}", brief(&chat));
    let cut = chat.iter().find(|item| item.0 == "tool_result").unwrap();
    assert!(cut.1.contains("removed"), "{cut:?}");
    engine.kill();

    // The next engine, a file that is another one with the same in it, and an
    // import of everything.
    let with_file = [CLAUDE, TERMINAL].contains(&agent);
    if with_file {
        let (path, copy) = (transcript(home), home.join("copy"));
        std::fs::copy(&path, &copy).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::copy(&copy, &path).unwrap();
    }
    let engine = Engine::start(home, shim).await;
    assert!(engine.post("/chats/import", json!({})).await.0);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(engine.chat().await, chat);

    // It goes on.
    engine.launch(agent, home, true, "please 2").await;
    let mut all = chat.clone();
    all.extend(turn_of(agent, 2));
    comes_to(&engine, &all).await;
    engine.kill();
    let engine = Engine::start(home, shim).await;
    comes_to_after_a_kill(&engine, agent, &all).await;
    if [CLAUDE, CODEX].contains(&agent) {
        engine.stop().await;
        outside(home, agent, "please 3");
        all.extend(turn_of(agent, 3));
        reads(&engine, &all).await;
    } else {
        engine.stop().await;
    }
    // What is left of it stays from now on.
    engine.keep(None, None, None).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    engine.kill();
    assert!(!has_output(home, 1) && has_output(home, 2));
    let more = all[chat.len()..].iter();
    said.extend(
        more.filter(|it| !it.0.starts_with("tool"))
            .map(|it| it.1.clone()),
    );
    assert_eq!(said_of(home), said);

    // To a backup, away, and back.
    age(home, shim, 100).await;
    let backups = home.join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    let engine = Engine::start(home, shim).await;
    engine.keep(Some(30), None, Some(&backups)).await;
    engine.has_done(|| said_of(home).is_empty()).await;
    let chat = engine.chat_of(SESSION).await;
    assert!(chat.is_empty(), "{:#?}", brief(&chat));
    engine.kill();
    let engine = Engine::start(home, shim).await;
    assert!(engine.post("/chats/import", json!({})).await.0);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(said_of(home).is_empty(), "a deleted chat came back");
    let from = finished(&backups).remove(0);
    let (ok, said_so) = engine
        .post("/chats/backup/import", json!({ "path": from }))
        .await;
    assert!(ok, "{said_so}");
    engine.has_done(|| !said_of(home).is_empty()).await;
    assert_eq!(engine.chat().await, all);
    // And goes on, as it did.
    engine.launch(agent, home, true, "please 4").await;
    shows(&engine, "please 4").await;
    engine.at_its_prompt().await;
    assert_eq!(engine.chat().await[..all.len()], all);
    engine.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_output_of_an_opencode_stays_away() {
    old_output_stays_away(("opencode", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_output_of_a_pi_stays_away() {
    old_output_stays_away(("pi", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_output_of_a_copilot_stays_away() {
    old_output_stays_away(("copilot", None)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_output_of_a_claude_stays_away() {
    old_output_stays_away(CLAUDE).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_output_of_a_claude_terminal_stays_away() {
    old_output_stays_away(TERMINAL).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn old_output_of_a_codex_stays_away() {
    old_output_stays_away(CODEX).await;
}

// ── Kills ────────────────────────────────────────────────────────────────

const PROVIDERS: [&str; 6] = ["claude", "codex", "opencode", "pi", "copilot", "acp"];

/// Numbers that are different in every run; the first one is printed.
struct Dice(u64);

impl Dice {
    fn new() -> Self {
        let given = std::env::var("WKS_SEED").ok();
        let seed = given.map_or_else(|| now() as u64, |given| given.parse().unwrap());
        println!("WKS_SEED={seed}");
        Self(seed | 1)
    }

    fn below(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % most
    }
}

const PUT: &str = "INSERT INTO items (chat, id, seq, kind, at, body, source)
     VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6)";

/// `count` chats that stopped `age(n)` days ago, each with `kb` of output.
fn seed(home: &Path, count: usize, kb: usize, age: impl Fn(usize) -> i64) {
    let mut state = open(&home.join("data/state.db"));
    let mut saved = chats(home);
    let (state, chats) = (state.transaction().unwrap(), saved.transaction().unwrap());
    let mut dice = Dice(7);
    for n in 0..count {
        let (id, at) = (format!("chat-{n:05}"), now() - age(n) * DAY);
        let provider = PROVIDERS[n % PROVIDERS.len()];
        let row = "INSERT INTO sessions (id, name, project, cwd, worktree_path, state, created_at,
                     last_event_at, provider, transport, title, user_prompt_count)
                   VALUES (?1, 'x', 'x', '/work', '/work', 'done', ?2, ?2, ?3, 'managed', ?4, 2)";
        let title = format!("title {n}");
        state
            .execute(row, params![id, at, provider, title])
            .unwrap();
        let mut items: Vec<(&str, Value, Option<String>)> = Vec::new();
        for turn in 0..2 {
            items.push((
                "user_message",
                json!({"text": format!("question {turn} of {id}")}),
                None,
            ));
            for call in 0..4 {
                let call = format!("{turn}-{call}");
                let input = json!({"command": "ls"});
                items.push((
                    "tool_use",
                    json!({"name": "Bash", "id": call, "input": input}),
                    Some(format!("t:{call}")),
                ));
                let line = format!("OUTPUT {:016x} {id} ", dice.below(u64::MAX));
                let text = line.repeat(kb * 1024 / 8 / line.len() + 1);
                let result = json!({"tool_use_id": call, "content": text, "is_error": false});
                items.push(("tool_result", result, Some(format!("r:{call}"))));
            }
            items.push((
                "assistant_text",
                json!({"text": format!("answer {turn} of {id}")}),
                None,
            ));
        }
        let row =
            "INSERT INTO chats (session_id, agent_id, provider, cwd, seq, revision, created_at, updated_at)
                   VALUES (?1, '', ?2, '/work', ?3, 1, ?4, ?4)";
        let last = items.len() as i64;
        chats
            .execute(row, params![id, provider, last, at * 1000])
            .unwrap();
        let chat = chats.last_insert_rowid();
        for (n, (kind, body, source)) in items.into_iter().enumerate() {
            let row = params![chat, n as i64, n as i64 + 1, kind, body.to_string(), source];
            chats.execute(PUT, row).unwrap();
        }
    }
    state.commit().unwrap();
    chats.commit().unwrap();
}

/// The chats of a file by session: what was said, and everything.
fn sums(path: &Path) -> BTreeMap<String, (u64, u64)> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    conn.busy_timeout(Duration::from_secs(20)).unwrap();
    let of = "SELECT c.session_id, c.agent_id, i.id, i.kind, i.body FROM chats c
                LEFT JOIN items i ON i.chat = c.rowid ORDER BY c.session_id, c.agent_id, i.id";
    let mut found = conn.prepare(of).unwrap();
    let mut rows = found.query([]).unwrap();
    let mut sums: HashMap<String, (DefaultHasher, DefaultHasher)> = HashMap::new();
    while let Some(row) = rows.next().unwrap() {
        let id: String = row.get(0).unwrap();
        let agent: String = row.get(1).unwrap();
        // Not all there yet, so nobody sees it; or the agent at work.
        if agent.starts_with('\u{1}') || id == SESSION {
            continue;
        }
        let kind: String = row.get(3).unwrap();
        let body: String = row.get(4).unwrap();
        let (said, all) = sums.entry(id).or_default();
        if !kind.starts_with("tool") {
            body.hash(said);
        }
        (agent, row.get::<_, i64>(2).unwrap(), kind, body).hash(all);
    }
    let sum = |(said, all): (DefaultHasher, DefaultHasher)| (said.finish(), all.finish());
    sums.into_iter().map(|(id, both)| (id, sum(both))).collect()
}

fn is_sound(path: &Path) {
    let found: String = (open(path))
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(found, "ok", "{}", path.display());
}

fn listed(home: &Path) -> BTreeSet<String> {
    let state = open(&home.join("data/state.db"));
    let mut found = state.prepare("SELECT id FROM sessions").unwrap();
    let rows = found.query_map([], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// The whole backups in `folder`.
fn finished(folder: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(folder).unwrap();
    let files = files.map(|file| file.unwrap().path());
    let mut files: Vec<_> = files.filter(|it| it.extension().unwrap() == "db").collect();
    files.sort();
    files
}

fn partials(folder: &Path) -> usize {
    std::fs::read_dir(folder).unwrap().count() - finished(folder).len()
}

fn size(home: &Path) -> u64 {
    std::fs::metadata(home.join("data/chats.db")).unwrap().len() >> 20
}

/// How long reading a chat and sending a message take meanwhile.
async fn times(engine: &Engine, id: &str, what: &str, until: impl AsyncFn() -> bool) {
    let (mut reads, mut lists, mut sent) = (Vec::new(), Vec::new(), Vec::new());
    let has_agent = !engine.mode().await.is_empty();
    while !until().await {
        let began = Instant::now();
        let chat = engine
            .get(&format!("/sessions/{id}/conversation?limit=50"))
            .await;
        assert!(!chat["items"].as_array().unwrap().is_empty());
        reads.push(began.elapsed());
        let began = Instant::now();
        engine.get("/history?limit=50").await;
        lists.push(began.elapsed());
        if has_agent && lists.len() % 20 == 1 {
            let began = Instant::now();
            sends(engine, "and now?").await;
            sent.push(began.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for (name, mut took) in [
        ("reads of a chat", reads),
        ("reads of History", lists),
        ("messages", sent),
    ] {
        if took.is_empty() {
            continue;
        }
        took.sort();
        let at = |of: usize| took[(took.len() * of / 1000).min(took.len() - 1)];
        println!(
            "{what}: {} {name}, half in {:?}, 99% in {:?}, all in {:?}",
            took.len(),
            at(500),
            at(990),
            at(1000)
        );
    }
}

/// An engine that is killed `kills` times at some point of `begin`'s work.
/// `check` sees what each leaves; the last one finishes it.
async fn killed(
    (home, shim): (&Path, &Path),
    (what, kills, within): (&str, usize, Duration),
    dice: &mut Dice,
    begin: impl AsyncFn(&Engine),
    check: impl Fn(),
) -> Engine {
    for _ in 0..kills {
        let engine = Engine::start(home, shim).await;
        begin(&engine).await;
        // Mostly in the middle of it, now and then before.
        let begun = Instant::now();
        while dice.below(50) > 0
            && engine.kept().await["work"].is_null()
            && begun.elapsed() < Duration::from_secs(2)
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let after = Duration::from_micros(dice.below(within.as_micros() as u64));
        tokio::time::sleep(after).await;
        let work = engine.kept().await["work"].take();
        engine.kill();
        println!("killed after {after:?} of {what}, at {work}");
        check();
    }
    let engine = Engine::start(home, shim).await;
    begin(&engine).await;
    engine
}

#[tokio::test(flavor = "multi_thread")]
async fn no_kill_loses_or_doubles_a_chat() {
    let Some(shim) = shim() else {
        eprintln!("skipping: build crates/workspacer-shim with --bins first");
        return;
    };
    let (count, kb) = (size_of("WKS_CHATS", 80), size_of("WKS_CHAT_KB", 128));
    let (kills, mut dice) = (size_of("WKS_KILLS", 3), Dice::new());
    let within = Duration::from_millis((count * kb / 20).clamp(300, 20_000) as u64);
    let tmp = home();
    let (home, shim) = (tmp.path(), shim.as_path());
    Engine::start(home, shim).await.kill();
    // A quarter is to expire, half has old output, a quarter is young.
    let age = |n: usize| [300, 100, 100, 5][n % 4];
    seed(home, count, kb, age);
    let saved = home.join("data/chats.db");
    let first = sums(&saved);
    assert_eq!(first.len(), count);
    let (is_old, is_young) = (
        |id: &str| age(id[5..].parse().unwrap()) == 300,
        |id: &str| age(id[5..].parse().unwrap()) == 5,
    );
    println!("{count} chats in {} MB", size(home));

    // Tool output.
    let said_is_there = || {
        let now = sums(&saved);
        assert_eq!(now.len(), count);
        for (id, sum) in &now {
            assert_eq!(sum.0, first[id].0, "what was said in {id}");
            assert!(!is_young(id) || *sum == first[id], "{id} is young");
        }
    };
    let trim = async |engine: &Engine| engine.keep(None, Some(89), None).await;
    let work = ("taking tool output out", kills, within);
    let began = Instant::now();
    let engine = killed((home, shim), work, &mut dice, trim, said_is_there).await;
    let is_done = async || {
        let kept = engine.kept().await;
        assert!(kept["problem"].is_null(), "{kept}");
        kept["work"].is_null() && {
            let left = "SELECT COUNT(DISTINCT chat) FROM items WHERE instr(body, 'OUTPUT')";
            let left: i64 = chats(home).query_row(left, [], |r| r.get(0)).unwrap();
            left == (count / 4) as i64
        }
    };
    // Somebody works with an agent meanwhile.
    if kills == 0 {
        engine.spawn(home, false, Some("hello")).await;
    }
    times(&engine, "chat-00003", "taking tool output out", is_done).await;
    if kills == 0 {
        engine.stop().await;
        engine.session("/forget", json!({})).await;
    }
    println!(
        "done after {:?}: {}",
        began.elapsed(),
        engine.kept().await["last"]
    );
    said_is_there();
    // What a kill left to give back goes with the next look at it.
    let most = (count * kb / 1024) as u64 * 2 / 5 + 3;
    let is_small = async |_: &Engine| size(home) <= most;
    engine.until("the space is given back", is_small).await;
    let small = size(home);
    println!("{small} MB are left");
    engine.kill();
    is_sound(&saved);
    let trimmed = sums(&saved);

    // Expiry, with a backup.
    let backups = home.join("backups");
    std::fs::create_dir(&backups).unwrap();
    let each_is_somewhere = || {
        let now = sums(&saved);
        let mut copied = BTreeMap::new();
        for file in finished(&backups) {
            is_sound(&file);
            copied.extend(sums(&file));
        }
        for (id, sum) in &trimmed {
            let found = now.get(id).or_else(|| copied.get(id));
            assert_eq!(found, Some(sum), "{id}");
            assert!(is_old(id) || now.contains_key(id), "{id} is not that old");
        }
    };
    let expire = async |engine: &Engine| {
        let none = async |_: &Engine| partials(&backups) == 0;
        engine.until("a start leaves no half backup", none).await;
        // A day later.
        let yesterday = "UPDATE retention SET value = '0' WHERE key = 'backed_up_at'";
        chats(home).execute(yesterday, []).unwrap();
        engine.keep(Some(200), Some(89), Some(&backups)).await;
    };
    let work = ("letting chats expire", kills, within / 2);
    let engine = killed((home, shim), work, &mut dice, expire, each_is_somewhere).await;
    let left = || sums(&saved).len() == count - count / 4;
    times(&engine, "chat-00003", "letting chats expire", async || {
        engine.kept().await["work"].is_null() && left()
    })
    .await;
    println!("expired: {}", engine.kept().await["last"]);
    engine.kill();
    each_is_somewhere();
    Engine::start(home, shim).await.kill();
    let there: BTreeSet<String> = sums(&saved).into_keys().collect();
    assert_eq!(listed(home), there, "History and the chats agree");

    // A backup of the rest.
    let all = home.join("all");
    std::fs::create_dir(&all).unwrap();
    let rest = sums(&saved);
    let back_up = async |engine: &Engine| {
        let (ok, why) = engine.post("/chats/backup", json!({ "folder": all })).await;
        assert!(ok, "{why}");
    };
    let whole = || {
        assert_eq!(sums(&saved), rest);
        for file in finished(&all) {
            assert_eq!(sums(&file), rest);
        }
    };
    let work = ("a backup", kills, within / 4);
    let engine = killed((home, shim), work, &mut dice, back_up, whole).await;
    engine.has_done(|| partials(&all) == 0).await;
    let kept = engine.kept().await;
    assert_eq!(kept["last_backup"]["chats"], rest.len(), "{kept}");
    println!("backed up: {}", kept["last_backup"]);
    engine.kill();
    whole();

    // Both backups on another computer.
    let tmp = self::home();
    let other = tmp.path();
    let saved = other.join("data/chats.db");
    let none_is_half = || {
        for (id, sum) in sums(&saved) {
            assert_eq!(sum, trimmed[&id], "{id}");
        }
    };
    let mut from = finished(&backups);
    from.push(finished(&all).pop().unwrap());
    for file in &from {
        let bring = async |engine: &Engine| {
            let (ok, why) = engine
                .post("/chats/backup/import", json!({ "path": file }))
                .await;
            assert!(ok, "{why}");
        };
        let work = ("an import", kills, within / 4);
        let engine = killed((other, shim), work, &mut dice, bring, none_is_half).await;
        let of = sums(file).len();
        engine.has_done(|| true).await;
        let kept = engine.kept().await["last_import"].take();
        let (added, there) = (&kept["added"], &kept["there"]);
        assert_eq!(
            added.as_u64().unwrap() + there.as_u64().unwrap(),
            of as u64,
            "{kept}"
        );
        println!("imported: {kept}");
        engine.kill();
    }
    assert_eq!(sums(&saved), trimmed, "every chat is back, once");
    assert_eq!(listed(other).len(), count);
    is_sound(&saved);
    let titles = "SELECT COUNT(*) FROM sessions WHERE title LIKE 'title %'";
    let titles: i64 = (open(&other.join("data/state.db")))
        .query_row(titles, [], |r| r.get(0))
        .unwrap();
    assert_eq!(titles, count as i64);
}
