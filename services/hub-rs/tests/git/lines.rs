//! `git.applyLines` and `git.undoDiscard`, against real repositories.
use super::{fixture_git, isolated, setup};
use serde_json::{Value, json};
use std::path::Path;
use workspacer_hub::services::workspace::git::call;

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    std::fs::write(root.join(name), bytes).unwrap();
}
fn read(root: &Path, name: &str) -> Vec<u8> {
    std::fs::read(root.join(name)).unwrap()
}
fn commit(root: &Path) {
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
}
/// What the index holds, byte for byte.
fn staged(root: &Path, name: &str) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(["cat-file", "blob", &format!(":{name}")])
        .output()
        .unwrap();
    assert!(output.status.success(), "{name} is not in the index");
    output.stdout
}
async fn diff(root: &Path, name: &str, more: Value) -> String {
    let mut params = json!({"cwd":root,"path":name});
    for (key, value) in more.as_object().unwrap() {
        params[key] = value.clone();
    }
    let answer = call("git.diff", params).await.unwrap();
    answer["diff"].as_str().unwrap().to_owned()
}
/// The changed lines of `diff` that read `picked`, as numbers; all for `["*"]`.
fn rows(diff: &str, picked: &[&str]) -> Vec<usize> {
    let mut hunk = false;
    let mut rows = Vec::new();
    for (at, line) in diff.split('\n').enumerate() {
        hunk |= line.starts_with("@@ ");
        if hunk
            && line.starts_with(['+', '-'])
            && (picked == ["*"] || picked.contains(&line.trim_end_matches('\r')))
        {
            rows.push(at);
        }
    }
    rows
}
async fn apply(
    root: &Path,
    name: &str,
    action: &str,
    diff: &str,
    lines: Vec<usize>,
) -> Result<Value, String> {
    let params = json!({"cwd":root,"path":name,"action":action,"diff":diff,"lines":lines});
    call("git.applyLines", params)
        .await
        .map_err(|error| error.to_string())
}
/// Read the diff the action is about and pick `picked` of it.
async fn pick(root: &Path, name: &str, action: &str, picked: &[&str]) -> Result<Value, String> {
    let text = diff(root, name, json!({"staged":action == "unstage"})).await;
    apply(root, name, action, &text, rows(&text, picked)).await
}
async fn undo(root: &Path, name: &str, undo: &Value) -> Result<Value, String> {
    call(
        "git.undoDiscard",
        json!({"cwd":root,"path":name,"undo":undo}),
    )
    .await
    .map_err(|error| error.to_string())
}

#[tokio::test]
async fn picked_lines_are_staged_unstaged_and_discarded() {
    if isolated("lines::picked_lines_are_staged_unstaged_and_discarded") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let old: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    write(root, "a.txt", &old);
    commit(root);
    let new = old
        .replace("line 3\n", "three\n")
        .replace("line 4\n", "four\n")
        .replace("line 25\n", "line 25\nmore\n");
    write(root, "a.txt", &new);

    let one = old.replace("line 3\n", "three\n");
    pick(root, "a.txt", "stage", &["-line 3", "+three"])
        .await
        .unwrap();
    assert_eq!(staged(root, "a.txt"), one.as_bytes());
    assert_eq!(read(root, "a.txt"), new.as_bytes());

    // Partly staged: discarding takes only what is not, and can be undone.
    let done = pick(root, "a.txt", "discard", &["+more"]).await.unwrap();
    let less = new.replace("more\n", "");
    assert_eq!(read(root, "a.txt"), less.as_bytes());
    assert_eq!(staged(root, "a.txt"), one.as_bytes());
    undo(root, "a.txt", &done["undo"]).await.unwrap();
    assert_eq!(read(root, "a.txt"), new.as_bytes());
    // Once.
    let error = undo(root, "a.txt", &done["undo"]).await.unwrap_err();
    assert!(error.contains("can no longer be undone"), "{error}");

    pick(root, "a.txt", "unstage", &["*"]).await.unwrap();
    assert_eq!(staged(root, "a.txt"), old.as_bytes());
    pick(root, "a.txt", "stage", &["*"]).await.unwrap();
    assert_eq!(staged(root, "a.txt"), new.as_bytes());
    pick(root, "a.txt", "unstage", &["-line 4", "+four"])
        .await
        .unwrap();
    let kept = new.replace("four\n", "line 4\n");
    assert_eq!(staged(root, "a.txt"), kept.as_bytes());
    assert_eq!(
        fixture_git(root, &["status", "--porcelain"]),
        "MM a.txt",
        "nothing left beside the file"
    );
}

#[tokio::test]
async fn a_diff_that_is_no_longer_the_files_is_refused() {
    if isolated("lines::a_diff_that_is_no_longer_the_files_is_refused") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    write(root, "a.txt", "one\ntwo\n");
    commit(root);
    write(root, "a.txt", "one\n2\n");
    let seen = diff(root, "a.txt", json!({})).await;
    let lines = rows(&seen, &["*"]);
    write(root, "a.txt", "one\n2\nthree\n");
    for action in ["stage", "discard", "unstage"] {
        let error = apply(root, "a.txt", action, &seen, lines.clone())
            .await
            .unwrap_err();
        assert!(error.contains("changed since"), "{action}: {error}");
    }
    assert_eq!(read(root, "a.txt"), b"one\n2\nthree\n");
    assert_eq!(staged(root, "a.txt"), b"one\ntwo\n");

    // Rows that are not changed lines, none, and lists of something else.
    let now = diff(root, "a.txt", json!({})).await;
    for lines in [
        json!([0]),
        json!([9999]),
        json!([]),
        json!(["6"]),
        json!([-1]),
        json!(null),
    ] {
        let params = json!({"cwd":root,"path":"a.txt","action":"discard","diff":now,"lines":lines});
        assert!(call("git.applyLines", params).await.is_err(), "{lines}");
    }
    for params in [
        json!({"action":"commit"}),
        json!({"path":""}),
        json!({"path":"../a.txt"}),
        json!({"Action":"stage"}),
        json!({"Lines":[1]}),
        json!({"diff":7}),
    ] {
        let mut request = json!({"cwd":root,"path":"a.txt","action":"stage","diff":now,"lines":rows(&now, &["*"])});
        for (key, value) in params.as_object().unwrap() {
            request[key] = value.clone();
        }
        assert!(call("git.applyLines", request).await.is_err(), "{params}");
    }
    assert_eq!(read(root, "a.txt"), b"one\n2\nthree\n");
    assert_eq!(staged(root, "a.txt"), b"one\ntwo\n");
}

#[tokio::test]
async fn an_undo_touches_only_what_the_discard_left() {
    if isolated("lines::an_undo_touches_only_what_the_discard_left") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    write(root, "a.txt", "one\n");
    write(root, "b.txt", "one\n");
    commit(root);
    write(root, "a.txt", "one\nmine\n");
    let done = pick(root, "a.txt", "discard", &["*"]).await.unwrap();

    // Another file, another repository, a made-up name.
    let other = setup();
    write(other.path(), "a.txt", "one\n");
    for (cwd, path, token) in [
        (root, "b.txt", done["undo"].clone()),
        (other.path(), "a.txt", done["undo"].clone()),
        (root, "a.txt", json!("0".repeat(32))),
        (root, "a.txt", json!("")),
        (root, "../a.txt", done["undo"].clone()),
        (root, "a.txt", json!(7)),
    ] {
        assert!(undo(cwd, path, &token).await.is_err(), "{path} {token}");
    }
    write(root, "a.txt", "one\nlater\n");
    let error = undo(root, "a.txt", &done["undo"]).await.unwrap_err();
    assert!(error.contains("left as it is"), "{error}");
    assert_eq!(read(root, "a.txt"), b"one\nlater\n");
    // Refused is not used up.
    write(root, "a.txt", "one\n");
    undo(root, "a.txt", &done["undo"]).await.unwrap();
    assert_eq!(read(root, "a.txt"), b"one\nmine\n");
}

#[tokio::test]
async fn whole_file_discards_can_be_undone_and_take_one_file() {
    if isolated("lines::whole_file_discards_can_be_undone_and_take_one_file") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    write(root, "a.txt", "one\n");
    commit(root);
    let discard = |path: &'static str| call("git.discard", json!({"cwd":root,"path":path}));

    write(root, "a.txt", b"\xff\0edited");
    let done = discard("a.txt").await.unwrap();
    assert_eq!(read(root, "a.txt"), b"one\n");
    undo(root, "a.txt", &done["undo"]).await.unwrap();
    assert_eq!(read(root, "a.txt"), b"\xff\0edited");

    // A deletion comes back, and goes again.
    std::fs::remove_file(root.join("a.txt")).unwrap();
    let done = discard("a.txt").await.unwrap();
    assert_eq!(read(root, "a.txt"), b"one\n");
    undo(root, "a.txt", &done["undo"]).await.unwrap();
    assert!(!root.join("a.txt").exists());
    discard("a.txt").await.unwrap();

    // Its name is a pattern that fits the other one too.
    write(root, "n[1].txt", "new\n");
    write(root, "n1.txt", "keep\n");
    let done = discard("n[1].txt").await.unwrap();
    assert!(!root.join("n[1].txt").exists());
    assert_eq!(read(root, "n1.txt"), b"keep\n");
    write(root, "n[1].txt", "somebody else's\n");
    assert!(undo(root, "n[1].txt", &done["undo"]).await.is_err());
    assert_eq!(read(root, "n[1].txt"), b"somebody else's\n");
    std::fs::remove_file(root.join("n[1].txt")).unwrap();
    undo(root, "n[1].txt", &done["undo"]).await.unwrap();
    assert_eq!(read(root, "n[1].txt"), b"new\n");
    std::fs::remove_file(root.join("n[1].txt")).unwrap();

    // Deleted in the index, written again: the new file is what goes.
    fixture_git(root, &["rm", "--quiet", "--cached", "a.txt"]);
    discard("a.txt").await.unwrap();
    assert!(!root.join("a.txt").exists());
    assert_eq!(
        fixture_git(root, &["status", "--porcelain"]),
        "D  a.txt\n?? n1.txt"
    );
}

/// Two discards of one file at once, and staging everything meanwhile: none
/// may see the file while another has it out of its place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discards_at_the_same_time_take_turns() {
    if isolated("lines::discards_at_the_same_time_take_turns") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    write(root, "a.txt", "one\n");
    write(root, "b.txt", "one\n");
    commit(root);
    for round in 0..12 {
        let mine = format!("one\nmine {round}\n");
        write(root, "a.txt", &mine);
        let text = diff(root, "a.txt", json!({})).await;
        let lines = json!({"cwd":root,"path":"a.txt","action":"discard","diff":text,
            "lines":rows(&text, &["*"])});
        let whole = json!({"cwd":root,"path":"a.txt"});
        let calls = [
            ("git.discard", whole.clone()),
            ("git.discard", whole.clone()),
            ("git.applyLines", lines),
            ("git.discard", whole),
        ]
        .map(|(method, params)| tokio::spawn(call(method, params)));
        let mut undos = Vec::new();
        for done in calls {
            // The others find nothing left to discard.
            if let Ok(done) = done.await.unwrap() {
                undos.push(done["undo"].clone());
            }
        }
        assert_eq!(undos.len(), 1, "round {round}");
        assert_eq!(read(root, "a.txt"), b"one\n");
        undo(root, "a.txt", &undos[0]).await.unwrap();
        assert_eq!(read(root, "a.txt"), mine.as_bytes());

        write(root, "b.txt", &mine);
        let discard = tokio::spawn(call("git.discard", json!({"cwd":root,"path":"a.txt"})));
        let stage = tokio::spawn(call("git.stage", json!({"cwd":root})));
        let _ = discard.await.unwrap();
        stage.await.unwrap().unwrap();
        let status = fixture_git(root, &["status", "--porcelain"]);
        assert!(!status.contains('D') && !status.contains('?'), "{status}");
        fixture_git(root, &["reset", "--quiet", "--hard"]);
    }
}

/// What cannot be kept is not thrown away.
#[tokio::test]
async fn a_file_that_cannot_be_kept_is_not_discarded() {
    if isolated("lines::a_file_that_cannot_be_kept_is_not_discarded") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    write(root, "a.txt", "one\n");
    commit(root);
    for (name, text) in [("a.txt", "one\nmine"), ("new.txt", "mine too")] {
        // A file where git needs a folder for the copy. The commit's hash
        // changes with the time, and its folder can be the same one: then
        // other content is tried.
        let (bytes, taken) = (0..100)
            .find_map(|n| {
                let bytes = format!("{text} {n}\n");
                write(root, name, &bytes);
                let blob = fixture_git(root, &["hash-object", name]);
                let taken = root.join(".git/objects").join(&blob[..2]);
                (!taken.exists()).then_some((bytes, taken))
            })
            .expect("a free folder");
        std::fs::write(&taken, "").unwrap();
        let target = json!({"cwd":root,"path":name});
        let error = call("git.discard", target.clone()).await.unwrap_err();
        assert!(error.to_string().contains("was not discarded"), "{error}");
        assert_eq!(read(root, name), bytes.as_bytes());
        assert!(pick(root, name, "discard", &["*"]).await.is_err());
        assert_eq!(read(root, name), bytes.as_bytes());
        std::fs::remove_file(&taken).unwrap();
        let done = call("git.discard", target).await.unwrap();
        assert!(done["undo"].is_string());
    }
    // Nothing is left beside them.
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);

    // Too large to keep: discarded, and said by leaving `undo` out.
    let large = std::fs::File::create(root.join("large.bin")).unwrap();
    large.set_len(64 * 1024 * 1024 + 1).unwrap();
    let done = call("git.discard", json!({"cwd":root,"path":"large.bin"}))
        .await
        .unwrap();
    assert!(done.get("undo").is_none() && !root.join("large.bin").exists());
}

#[tokio::test]
async fn an_undo_makes_the_folders_again() {
    if isolated("lines::an_undo_makes_the_folders_again") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let name = "new/deep/a.txt";
    std::fs::create_dir_all(root.join("new/deep")).unwrap();
    write(root, name, "mine\n");
    let target = json!({"cwd":root,"path":name});
    let done = call("git.discard", target).await.unwrap();
    std::fs::remove_dir_all(root.join("new")).unwrap();

    // Something else has the folder's name: a link out of the repository.
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("new")).unwrap();
        assert!(undo(root, name, &done["undo"]).await.is_err());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        std::fs::remove_file(root.join("new")).unwrap();
    }
    undo(root, name, &done["undo"]).await.unwrap();
    assert_eq!(read(root, name), b"mine\n");

    // What the discard left there went with its folder: that is a change.
    fixture_git(root, &["add", "-A"]);
    write(root, name, "more\n");
    let done = pick(root, name, "discard", &["*"]).await.unwrap();
    std::fs::remove_dir_all(root.join("new")).unwrap();
    let error = undo(root, name, &done["undo"]).await.unwrap_err();
    assert!(error.contains("left as it is"), "{error}");
    assert!(!root.join("new").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn modes_and_links_are_kept() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    if isolated("lines::modes_and_links_are_kept") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let mode = |name: &str| {
        let meta = std::fs::metadata(root.join(name)).unwrap();
        meta.permissions().mode() & 0o777
    };
    let chmod = |name: &str, mode| {
        std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(mode)).unwrap()
    };
    write(root, "run.sh", "a\nb\n");
    symlink("run.sh", root.join("link")).unwrap();
    commit(root);
    write(root, "run.sh", "A\nb\nc\n");
    chmod("run.sh", 0o750);

    // Lines only: the new mode stays where it was, unstaged.
    pick(root, "run.sh", "stage", &["+c"]).await.unwrap();
    assert_eq!(staged(root, "run.sh"), b"a\nb\nc\n");
    assert!(fixture_git(root, &["ls-files", "-s", "run.sh"]).starts_with("100644"));
    let done = pick(root, "run.sh", "discard", &["*"]).await.unwrap();
    assert_eq!(
        (read(root, "run.sh"), mode("run.sh")),
        (b"a\nb\nc\n".to_vec(), 0o750)
    );
    chmod("run.sh", 0o700);
    assert!(undo(root, "run.sh", &done["undo"]).await.is_err());
    chmod("run.sh", 0o750);
    undo(root, "run.sh", &done["undo"]).await.unwrap();
    assert_eq!(
        (read(root, "run.sh"), mode("run.sh")),
        (b"A\nb\nc\n".to_vec(), 0o750)
    );

    // A new file keeps its mode in the index.
    write(root, "new.sh", "x\ny\n");
    chmod("new.sh", 0o755);
    let text = diff(root, "new.sh", json!({"untracked":true})).await;
    apply(root, "new.sh", "stage", &text, rows(&text, &["+y"]))
        .await
        .unwrap();
    assert_eq!(staged(root, "new.sh"), b"y\n");
    assert!(fixture_git(root, &["ls-files", "-s", "new.sh"]).starts_with("100755"));

    // A link is changed as a whole, as itself.
    std::fs::remove_file(root.join("link")).unwrap();
    symlink("new.sh", root.join("link")).unwrap();
    for action in ["stage", "discard"] {
        let error = pick(root, "link", action, &["*"]).await.unwrap_err();
        assert!(error.contains("link"), "{error}");
    }
    let done = call("git.discard", json!({"cwd":root,"path":"link"}))
        .await
        .unwrap();
    let to = || std::fs::read_link(root.join("link")).unwrap();
    assert_eq!(to(), Path::new("run.sh"));
    undo(root, "link", &done["undo"]).await.unwrap();
    assert_eq!(to(), Path::new("new.sh"));
    fixture_git(root, &["add", "link"]);
    assert!(pick(root, "link", "unstage", &["*"]).await.is_err());
    // A file that became a link.
    std::fs::remove_file(root.join("run.sh")).unwrap();
    symlink("new.sh", root.join("run.sh")).unwrap();
    fixture_git(root, &["add", "run.sh"]);
    let error = pick(root, "run.sh", "unstage", &["*"]).await.unwrap_err();
    assert!(error.contains("kind"), "{error}");
}

#[tokio::test]
async fn new_and_deleted_files_are_staged_in_part() {
    if isolated("lines::new_and_deleted_files_are_staged_in_part") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    // Before the first commit too.
    write(root, "new.txt", "one\ntwo\nthree");
    let text = diff(root, "new.txt", json!({"untracked":true})).await;
    apply(root, "new.txt", "stage", &text, rows(&text, &["+two"]))
        .await
        .unwrap();
    assert_eq!(staged(root, "new.txt"), b"two\n");
    assert_eq!(read(root, "new.txt"), b"one\ntwo\nthree");
    // It is tracked now, so that diff is not its diff any more.
    let error = apply(root, "new.txt", "stage", &text, rows(&text, &["*"]))
        .await
        .unwrap_err();
    assert!(error.contains("changed since"), "{error}");
    pick(root, "new.txt", "stage", &["+three"]).await.unwrap();
    assert_eq!(staged(root, "new.txt"), b"two\nthree");
    pick(root, "new.txt", "unstage", &["+three"]).await.unwrap();
    assert_eq!(staged(root, "new.txt"), b"two\n");
    // Its last line gone, a new file is no longer in the index.
    pick(root, "new.txt", "unstage", &["*"]).await.unwrap();
    assert_eq!(fixture_git(root, &["status", "--porcelain"]), "?? new.txt");

    let text = diff(root, "new.txt", json!({"untracked":true})).await;
    let done = apply(root, "new.txt", "discard", &text, rows(&text, &["+one"]))
        .await
        .unwrap();
    assert_eq!(read(root, "new.txt"), b"two\nthree");
    undo(root, "new.txt", &done["undo"]).await.unwrap();
    let done = apply(root, "new.txt", "discard", &text, rows(&text, &["*"]))
        .await
        .unwrap();
    assert!(!root.join("new.txt").exists());
    undo(root, "new.txt", &done["undo"]).await.unwrap();
    assert_eq!(read(root, "new.txt"), b"one\ntwo\nthree");

    // Marked with `add -N`.
    fixture_git(root, &["add", "-N", "new.txt"]);
    pick(root, "new.txt", "stage", &["+one"]).await.unwrap();
    assert_eq!(staged(root, "new.txt"), b"one\n");

    commit(root);
    std::fs::remove_file(root.join("new.txt")).unwrap();
    let error = pick(root, "new.txt", "discard", &["-two"])
        .await
        .unwrap_err();
    assert!(error.contains("deleted"), "{error}");
    pick(root, "new.txt", "stage", &["-two"]).await.unwrap();
    assert_eq!(staged(root, "new.txt"), b"one\nthree");
    pick(root, "new.txt", "stage", &["*"]).await.unwrap();
    assert_eq!(fixture_git(root, &["status", "--porcelain"]), "D  new.txt");
    pick(root, "new.txt", "unstage", &["-one"]).await.unwrap();
    assert_eq!(staged(root, "new.txt"), b"one\n");

    // A file git ignores has no changes to take.
    write(root, ".gitignore", "secret\n");
    write(root, "secret", "x\n");
    let text = diff(root, "secret", json!({"untracked":true})).await;
    for action in ["stage", "discard"] {
        let error = apply(root, "secret", action, &text, rows(&text, &["*"]))
            .await
            .unwrap_err();
        assert!(error.contains("ignores"), "{error}");
    }
}

#[tokio::test]
async fn line_endings_survive() {
    if isolated("lines::line_endings_survive") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    // CR LF kept as it is.
    write(root, "crlf.txt", "a\r\nb\r\nc\r\n");
    write(root, "end.txt", "a\nend");
    commit(root);
    write(root, "crlf.txt", "A\r\nb\r\nC\r\n");
    pick(root, "crlf.txt", "stage", &["-a", "+A"])
        .await
        .unwrap();
    assert_eq!(staged(root, "crlf.txt"), b"A\r\nb\r\nc\r\n");
    pick(root, "crlf.txt", "discard", &["*"]).await.unwrap();
    assert_eq!(read(root, "crlf.txt"), b"A\r\nb\r\nc\r\n");

    // The last line has no newline.
    write(root, "end.txt", "a\nend\nmore");
    let error = pick(root, "end.txt", "stage", &["+more"])
        .await
        .unwrap_err();
    assert!(error.contains("no newline"), "{error}");
    assert_eq!(staged(root, "end.txt"), b"a\nend");
    pick(root, "end.txt", "stage", &["*"]).await.unwrap();
    assert_eq!(staged(root, "end.txt"), b"a\nend\nmore");
    pick(root, "end.txt", "unstage", &["*"]).await.unwrap();
    assert_eq!(staged(root, "end.txt"), b"a\nend");
    pick(root, "end.txt", "discard", &["*"]).await.unwrap();
    assert_eq!(read(root, "end.txt"), b"a\nend");

    // LF in git, CR LF here.
    fixture_git(root, &["config", "core.autocrlf", "true"]);
    write(root, "auto.txt", "a\r\nb\r\nc\r\n");
    fixture_git(root, &["add", "auto.txt"]);
    fixture_git(root, &["commit", "--quiet", "-m", "auto"]);
    assert_eq!(staged(root, "auto.txt"), b"a\nb\nc\n");
    write(root, "auto.txt", "A\r\nb\r\nC\r\n");
    pick(root, "auto.txt", "stage", &["-a", "+A"])
        .await
        .unwrap();
    assert_eq!(staged(root, "auto.txt"), b"A\nb\nc\n");
    let done = pick(root, "auto.txt", "discard", &["*"]).await.unwrap();
    assert_eq!(read(root, "auto.txt"), b"A\r\nb\r\nc\r\n");
    undo(root, "auto.txt", &done["undo"]).await.unwrap();
    assert_eq!(read(root, "auto.txt"), b"A\r\nb\r\nC\r\n");
    write(root, "auto.txt", "A\r\nb\nC\r\n");
    let error = pick(root, "auto.txt", "discard", &["*"]).await.unwrap_err();
    assert!(error.contains("mixes line endings"), "{error}");
    assert_eq!(read(root, "auto.txt"), b"A\r\nb\nC\r\n");
    write(root, "fresh.txt", "x\r\ny\r\n");
    let text = diff(root, "fresh.txt", json!({"untracked":true})).await;
    apply(root, "fresh.txt", "stage", &text, rows(&text, &["+y"]))
        .await
        .unwrap();
    assert_eq!(staged(root, "fresh.txt"), b"y\n");
}

#[tokio::test]
async fn files_that_are_not_their_diffs_text_are_refused() {
    if isolated("lines::files_that_are_not_their_diffs_text_are_refused") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    fixture_git(root, &["config", "filter.up.clean", "tr a-z A-Z"]);
    fixture_git(root, &["config", "filter.up.smudge", "tr A-Z a-z"]);
    fixture_git(root, &["config", "diff.up.textconv", "tr a-z A-Z <"]);
    write(
        root,
        ".gitattributes",
        "f filter=up\nc diff=up\nid ident\nu working-tree-encoding=UTF-16LE\n",
    );
    write(root, "u", b"a\0\n\0");
    write(root, "bin", b"a\0b\n");
    write(root, "latin", b"caf\xe9\nx\n");
    for name in ["f", "c"] {
        write(root, name, "a\nb\n");
    }
    write(root, "id", "$Id$\nb\n");
    commit(root);
    write(root, "u", b"a\0\n\0b\0\n\0");
    write(root, "bin", b"a\0c\n");
    write(root, "latin", b"caf\xe9s\nx\n");
    for name in ["f", "c"] {
        write(root, name, "a\nb\nc\n");
    }
    write(root, "id", "$Id: 0123 $\nb\nc\n");
    for (name, actions, why) in [
        ("f", &["stage", "discard"][..], "another form"),
        ("u", &["stage", "discard"], "another form"),
        ("c", &["stage", "discard"], "text converter"),
        ("latin", &["stage", "discard"], "UTF-8"),
        ("id", &["discard"], "another form"),
        ("bin", &["stage", "discard"], "binary"),
    ] {
        let before = (read(root, name), staged(root, name));
        for action in actions {
            let text = diff(root, name, json!({})).await;
            // A binary diff has no lines; any number must do for the refusal.
            let lines = match rows(&text, &["*"]) {
                none if none.is_empty() => vec![1],
                some => some,
            };
            let error = apply(root, name, action, &text, lines).await.unwrap_err();
            assert!(error.contains(why), "{name} {action}: {error}");
        }
        assert_eq!((read(root, name), staged(root, name)), before, "{name}");
    }
    // Bytes that are not UTF-8 elsewhere in the file are no trouble.
    let far: String = (0..20).map(|n| format!("{n}\n")).collect();
    write(
        root,
        "far",
        [b"caf\xe9\n".as_slice(), far.as_bytes()].concat(),
    );
    fixture_git(root, &["add", "far"]);
    let more = [b"caf\xe9\n".as_slice(), far.as_bytes(), b"end\n"].concat();
    write(root, "far", &more);
    pick(root, "far", "stage", &["+end"]).await.unwrap();
    assert_eq!(staged(root, "far"), more);
}

#[tokio::test]
async fn renames_conflicts_submodules_and_folders() {
    if isolated("lines::renames_conflicts_submodules_and_folders") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let old: String = (0..40).map(|n| format!("line {n}\n")).collect();
    write(root, "old.txt", &old);
    write(root, "both.txt", "base\n");
    std::fs::create_dir(root.join("dir")).unwrap();
    write(root, "dir/x", "x\n");
    commit(root);
    fixture_git(root, &["mv", "old.txt", "new.txt"]);
    write(root, "new.txt", old.replace("line 7\n", "seven\n"));
    fixture_git(root, &["add", "-A"]);
    let text = diff(root, "new.txt", json!({"staged":true,"oldPath":"old.txt"})).await;
    let mut params = json!({"cwd":root,"path":"new.txt","oldPath":"old.txt","action":"unstage","diff":text,"lines":rows(&text, &["*"])});
    call("git.applyLines", params.clone()).await.unwrap();
    assert_eq!(staged(root, "new.txt"), old.as_bytes());
    assert_eq!(
        fixture_git(root, &["status", "--porcelain"]),
        "RM old.txt -> new.txt"
    );
    params["oldPath"] = json!("../old.txt");
    assert!(call("git.applyLines", params).await.is_err());

    // A folder is not one file.
    write(root, "dir/x", "y\n");
    let text = diff(root, "dir", json!({})).await;
    for action in ["stage", "discard"] {
        assert!(
            apply(root, "dir", action, &text, rows(&text, &["*"]))
                .await
                .is_err()
        );
    }

    fixture_git(root, &["commit", "--quiet", "-am", "renamed"]);
    let main = fixture_git(root, &["symbolic-ref", "--short", "HEAD"]);
    fixture_git(root, &["checkout", "--quiet", "-b", "other"]);
    write(root, "both.txt", "theirs\n");
    fixture_git(root, &["commit", "--quiet", "-am", "theirs"]);
    fixture_git(root, &["checkout", "--quiet", &main]);
    write(root, "both.txt", "ours\n");
    fixture_git(root, &["commit", "--quiet", "-am", "ours"]);
    let merged = std::process::Command::new("git")
        .current_dir(root)
        .args(["merge", "--quiet", "other"])
        .output()
        .unwrap();
    assert!(!merged.status.success());
    let before = read(root, "both.txt");
    for action in ["stage", "discard", "unstage"] {
        let error = pick(root, "both.txt", action, &["*"]).await;
        let error = match error {
            // Its diff has no lines on one side.
            Err(error) if !error.contains("Pick at least") => error,
            _ => {
                let text = diff(root, "both.txt", json!({"staged":true})).await;
                apply(root, "both.txt", action, &text, vec![0])
                    .await
                    .unwrap_err()
            }
        };
        assert!(error.contains("conflict"), "{action}: {error}");
    }
    assert!(
        call("git.discard", json!({"cwd":root,"path":"both.txt"}))
            .await
            .is_err()
    );
    // Moved aside for the discard git refused, and back.
    assert_eq!(read(root, "both.txt"), before);
    fixture_git(root, &["merge", "--abort"]);

    let inner = setup();
    write(inner.path(), "x", "x\n");
    commit(inner.path());
    let url = inner.path().to_str().unwrap();
    fixture_git(
        root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
            url,
            "sub",
        ],
    );
    let error = pick(root, "sub", "unstage", &["*"]).await.unwrap_err();
    assert!(error.contains("submodule"), "{error}");
}

#[tokio::test]
async fn odd_names_and_odd_config_change_nothing() {
    if isolated("lines::odd_names_and_odd_config_change_nothing") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let names = if cfg!(windows) {
        vec!["a b.txt", "né.txt", "[a].txt", "-x"]
    } else {
        vec![
            "a b.txt", "né.txt", "[a].txt", "-x", ":(top)y", "q\"t", "b\\s", "tab\tx", "nl\nx",
            "end ",
        ]
    };
    for name in &names {
        write(root, name, "one\ntwo\n\nthree\n");
    }
    // Would be taken along by `[a].txt` read as a pattern.
    write(root, "a.txt", "keep\n");
    commit(root);
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("diff.context", "0"),
        ("diff.context", "50"),
        ("diff.interHunkContext", "9"),
        ("diff.suppressBlankEmpty", "true"),
        ("diff.algorithm", "histogram"),
        ("color.ui", "always"),
        ("diff.renames", "copies"),
        ("apply.whitespace", "fix"),
        ("apply.ignoreWhitespace", "change"),
        ("core.quotePath", "true"),
        ("core.abbrev", "40"),
    ] {
        fixture_git(root, &["config", key, value]);
        for name in &names {
            write(root, name, "one\nTWO  \n\nthree\nfour \n");
            write(root, "a.txt", "changed\n");
            pick(root, name, "stage", &["-two", "+TWO  "])
                .await
                .unwrap();
            assert_eq!(staged(root, name), b"one\nTWO  \n\nthree\n", "{key} {name}");
            pick(root, name, "discard", &["+four "]).await.unwrap();
            assert_eq!(read(root, name), b"one\nTWO  \n\nthree\n", "{key} {name}");
            pick(root, name, "unstage", &["*"]).await.unwrap();
            assert_eq!(staged(root, name), b"one\ntwo\n\nthree\n", "{key} {name}");
            assert_eq!(staged(root, "a.txt"), b"keep\n");
            assert_eq!(read(root, "a.txt"), b"changed\n");
        }
        fixture_git(root, &["config", "--unset", key]);
    }
}

#[tokio::test]
async fn a_linked_worktree_and_a_review_worktree() {
    if isolated("lines::a_linked_worktree_and_a_review_worktree") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    write(root, "a.txt", "one\n");
    commit(root);
    let holder = tempfile::tempdir().unwrap();
    let tree = holder.path().join("tree");
    fixture_git(
        root,
        &["worktree", "add", "--quiet", tree.to_str().unwrap()],
    );
    let mark = fixture_git(&tree, &["rev-parse", "--absolute-git-dir"]);
    for review in [false, true] {
        if review {
            write(
                Path::new(&mark),
                "workspacer-allocation.json",
                r#"{"review":true}"#,
            );
            // Would leave a file if anything ran it.
            let ran = holder
                .path()
                .join("ran")
                .display()
                .to_string()
                .replace('\\', "/");
            fixture_git(
                root,
                &["config", "filter.x.clean", &format!("touch '{ran}'; cat")],
            );
            write(&tree, ".gitattributes", "*.lfs filter=x\n");
        }
        write(&tree, "a.txt", "one\ntwo\nthree\n");
        pick(&tree, "a.txt", "stage", &["+two"]).await.unwrap();
        assert_eq!(staged(&tree, "a.txt"), b"one\ntwo\n");
        assert_eq!(staged(root, "a.txt"), b"one\n");
        let done = pick(&tree, "a.txt", "discard", &["*"]).await.unwrap();
        assert_eq!(read(&tree, "a.txt"), b"one\ntwo\n");
        assert!(undo(root, "a.txt", &done["undo"]).await.is_err());
        undo(&tree, "a.txt", &done["undo"]).await.unwrap();
        assert_eq!(read(&tree, "a.txt"), b"one\ntwo\nthree\n");
        pick(&tree, "a.txt", "unstage", &["*"]).await.unwrap();
    }
    write(&tree, "b.lfs", "x\n");
    let text = diff(&tree, "b.lfs", json!({"untracked":true})).await;
    let error = apply(&tree, "b.lfs", "stage", &text, rows(&text, &["*"]))
        .await
        .unwrap_err();
    assert!(error.contains("filter=x"), "{error}");
    assert!(!holder.path().join("ran").exists());
}

#[tokio::test]
async fn a_huge_diff_is_refused_and_a_huge_file_is_not() {
    if isolated("lines::a_huge_diff_is_refused_and_a_huge_file_is_not") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let big: String = (0..600_000).map(|n| format!("line {n}\n")).collect();
    write(root, "big.txt", &big);
    commit(root);
    let new = big.replace("line 300000\n", "changed\n") + "end\n";
    write(root, "big.txt", &new);
    pick(root, "big.txt", "stage", &["+end"]).await.unwrap();
    assert_eq!(staged(root, "big.txt"), (big.clone() + "end\n").as_bytes());
    pick(root, "big.txt", "discard", &["*"]).await.unwrap();
    assert_eq!(read(root, "big.txt"), (big + "end\n").as_bytes());

    write(root, "big.txt", "x\n");
    let error = pick(root, "big.txt", "discard", &["+x"]).await;
    // The added line is past the end of what was sent.
    assert!(error.is_err());
    let text = diff(root, "big.txt", json!({})).await;
    let error = apply(root, "big.txt", "discard", &text, vec![6])
        .await
        .unwrap_err();
    assert!(error.contains("too long"), "{error}");
    assert_eq!(read(root, "big.txt"), b"x\n");
}

/// Whatever is picked: staging changes only the index, taking it back gives
/// the old index, discarding gives a file whose undo is the old file, and all
/// that was not picked is still there to pick.
#[tokio::test]
async fn any_choice_of_lines_adds_up() {
    if isolated("lines::any_choice_of_lines_adds_up") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let mut seed = 7u64;
    let mut roll = move |sides: u64| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) % sides
    };
    write(root, "a.txt", "");
    commit(root);
    let mut refused = 0;
    for round in 0..60 {
        let mut side = |lines: u64| -> String {
            let mut text = String::new();
            for _ in 0..lines {
                text += [
                    "a",
                    "b",
                    "c",
                    "",
                    "d\r",
                    "-- e",
                    "++ f",
                    "@@ -1 +1 @@",
                    "\\ g",
                ][roll(9) as usize];
                text += "\n";
            }
            if roll(3) == 0 {
                text.pop();
            }
            text
        };
        let (old, new) = (side(round % 14), side((round * 5) % 17));
        write(root, "a.txt", &old);
        fixture_git(root, &["add", "a.txt"]);
        write(root, "a.txt", &new);
        let text = diff(root, "a.txt", json!({})).await;
        let picked: Vec<_> = rows(&text, &["*"])
            .into_iter()
            .filter(|_| roll(2) == 0)
            .collect();
        if picked.is_empty() {
            continue;
        }
        match apply(root, "a.txt", "discard", &text, picked.clone()).await {
            Ok(done) => {
                assert_eq!(staged(root, "a.txt"), old.as_bytes());
                undo(root, "a.txt", &done["undo"]).await.unwrap();
            }
            Err(error) => {
                assert!(error.contains("no newline"), "{error}");
                refused += 1;
            }
        }
        assert_eq!(read(root, "a.txt"), new.as_bytes(), "round {round}");
        match apply(root, "a.txt", "stage", &text, picked).await {
            Ok(_) => {}
            Err(error) => {
                assert!(error.contains("no newline"), "{error}");
                refused += 1;
            }
        }
        assert_eq!(read(root, "a.txt"), new.as_bytes(), "round {round}");
        if staged(root, "a.txt") != new.as_bytes() {
            pick(root, "a.txt", "stage", &["*"]).await.unwrap();
        }
        assert_eq!(staged(root, "a.txt"), new.as_bytes(), "round {round}");
    }
    assert!(refused < 40, "{refused} refusals");
}
