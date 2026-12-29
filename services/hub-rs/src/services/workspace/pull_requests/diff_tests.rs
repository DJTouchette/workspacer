//! `pr.diff` against stand-ins for each provider, and taking git's own diff
//! apart. Nothing here reaches a real server.
use super::{
    Service, diff,
    forge_tests::desk,
    remote::Kind,
    tests::{fake, git},
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

async fn read(service: &Service, url: &str) -> anyhow::Result<Value> {
    diff::diff(service, &service.parse(url, None).unwrap()).await
}

/// Each file as `status path<-old +added -deleted patch|missing`.
fn rows(answer: &Value) -> Vec<String> {
    let or = |value: &Value, none: &str| match value {
        Value::Null => none.to_owned(),
        Value::String(text) => text.replace('\n', "|"),
        value => value.to_string(),
    };
    answer["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            assert_eq!(f["patch"].is_null(), !f["missing"].is_null(), "{f}");
            format!(
                "{} {}<-{} +{} -{} {}",
                or(&f["status"], ""),
                or(&f["path"], ""),
                or(&f["oldPath"], ""),
                or(&f["added"], "?"),
                or(&f["deleted"], "?"),
                or(&f["patch"], &or(&f["missing"], "")),
            )
        })
        .collect()
}

#[tokio::test]
async fn github_files_come_with_their_patches_page_by_page() {
    let (service, seen) = fake(Arc::new(|request| {
        let value = match (request.path.as_str(), request.query.as_str()) {
            ("/github/repos/o/r/pulls/9", _) => {
                json!({"head": {"sha": "abc"}, "changed_files": 105})
            }
            ("/github/repos/o/r/pulls/9/files", "per_page=100&page=1") => {
                let mut files = vec![
                    json!({"filename": "a.rs", "status": "modified", "additions": 1, "deletions": 1,
                        "patch": "@@ -1 +1 @@\n-a\n+b"}),
                    json!({"filename": "new.rs", "previous_filename": "old.rs", "status": "renamed",
                        "additions": 0, "deletions": 0}),
                    json!({"filename": "Cargo.lock", "status": "modified", "additions": 9000, "deletions": 2}),
                ];
                files.extend((3..100).map(|n| json!({"filename": format!("f{n}"),
                    "status": "added", "additions": 1, "deletions": 0, "patch": "@@ -0,0 +1 @@\n+x"})));
                json!(files)
            }
            ("/github/repos/o/r/pulls/9/files", "per_page=100&page=2") => {
                json!([{"filename": "gone.rs", "status": "removed", "additions": 0, "deletions": 1,
                    "patch": "@@ -1 +0,0 @@\n-x"}])
            }
            _ => return (404, json!({"message": "Not Found"})),
        };
        (200, value)
    }))
    .await;
    let answer = read(&service, "https://github.com/o/r/pull/9")
        .await
        .unwrap();
    assert_eq!(answer["head"], "abc");
    // GitHub counted 105 and gave 101.
    assert_eq!(answer["truncated"], true);
    let rows = rows(&answer);
    assert_eq!(rows.len(), 101);
    assert_eq!(
        rows[..4],
        [
            "M a.rs<- +1 -1 @@ -1 +1 @@|-a|+b",
            "R new.rs<-old.rs +0 -0 noText",
            "M Cargo.lock<- +9000 -2 large",
            "A f3<- +1 -0 @@ -0,0 +1 @@|+x",
        ]
    );
    assert_eq!(rows[100], "D gone.rs<- +0 -1 @@ -1 +0,0 @@|-x");
    let seen = seen.lock().unwrap();
    assert!(
        seen.iter()
            .all(|s| s.method == "GET" && s.auth == "Bearer gh-token")
    );
}

/// The files must be of the commit the answer names.
#[tokio::test]
async fn a_push_while_reading_starts_over_once() {
    for (moves, works) in [(1, true), (9, false)] {
        let reads = AtomicUsize::new(0);
        let (service, _) = fake(Arc::new(move |request| {
            if request.path.ends_with("/files") {
                return (200, json!([]));
            }
            let at = reads.fetch_add(1, Ordering::SeqCst).min(moves);
            (
                200,
                json!({"head": {"sha": format!("c{at}")}, "changed_files": 0}),
            )
        }))
        .await;
        let answer = read(&service, "https://github.com/o/r/pull/9").await;
        assert_eq!(answer.is_ok(), works);
        if works {
            assert_eq!(answer.unwrap()["head"], "c1");
        } else {
            assert!(answer.unwrap_err().to_string().contains("pushed to"));
        }
    }
}

#[tokio::test]
async fn a_merge_requests_files_are_read_on_new_and_old_servers() {
    for (list, whole) in [("/diffs", false), ("/changes", true)] {
        let desk = desk(Kind::Gitlab, move |_, path| {
            let files = json!([
                {"old_path": "a.rs", "new_path": "a.rs", "diff": "@@ -1,2 +1,2 @@\n--- a\n+++ b\n c\n"},
                {"old_path": "old.rs", "new_path": "new.rs", "renamed_file": true,
                 "too_large": false, "diff": ""},
                {"old_path": "left", "new_path": "left", "diff": ""},
                {"old_path": "big", "new_path": "big", "too_large": true, "diff": ""},
                {"old_path": "logo.png", "new_path": "logo.png", "new_file": true,
                 "diff": "Binary files /dev/null and b/logo.png differ\n"},
                {"old_path": "x", "new_path": "x", "deleted_file": true, "diff": "@@ -1 +0,0 @@\n-x\n"},
            ]);
            match path.strip_prefix("/api/v4/projects/team%2Fapp/merge_requests/3") {
                Some("") => json!({"iid": 3, "sha": "old", "changes_count": "5",
                    "diff_refs": {"head_sha": "abc"}}),
                Some(rest) if rest == list && whole => json!({"changes": files}),
                Some(rest) if rest == list => files,
                _ => Value::Null,
            }
        })
        .await;
        let url = format!("{}/team/app/-/merge_requests/3", desk.site);
        let answer = read(&desk.service, &url).await.unwrap();
        assert_eq!(
            (&answer["head"], &answer["truncated"]),
            (&json!("abc"), &json!(false))
        );
        assert_eq!(
            rows(&answer),
            [
                "M a.rs<- +1 -1 @@ -1,2 +1,2 @@|--- a|+++ b| c|",
                "R new.rs<-old.rs +0 -0 noText",
                "M left<- +? -? unread",
                "M big<- +? -? large",
                "A logo.png<- +0 -0 noText",
                "D x<- +0 -1 @@ -1 +0,0 @@|-x|",
            ]
        );
    }
}

/// Git's own output, for the names and changes that are easy to misread.
#[test]
fn gits_diff_is_taken_apart() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let write = |name: &str, bytes: &[u8]| std::fs::write(dir.path().join(name), bytes).unwrap();
    git(&["init", "-q"]);
    let long: String = (0..40).map(|n| format!("line {n}\n")).collect();
    write("a file", b"one\n-- two\n\nthree");
    write("bin", &[0, 1, 2]);
    write("b/ c".trim_start_matches("b/"), b"same\n");
    write("moved", long.as_bytes());
    write("caf\u{e9}", b"x\n");
    write("gone", b"only here\n");
    git(&["add", "-A"]);
    git(&["commit", "-qm", "1"]);
    write("a file", b"one\n++ two\n\nthree\n");
    write("bin", &[0, 1, 3]);
    std::fs::rename(dir.path().join("moved"), dir.path().join("to b")).unwrap();
    write("caf\u{e9}", b"x\ny\n");
    std::fs::remove_file(dir.path().join("gone")).unwrap();
    write("empty new", b"");
    git(&["add", "-A"]);
    let files = diff::parse(&git(&["diff", "--cached", "-M"]));
    assert_eq!(
        rows(&json!({"files": files})),
        [
            "M a file<- +2 -2 @@ -1,4 +1,4 @@| one|--- two|+++ two| |-three|\\ No newline at end of file|+three|",
            "M bin<- +0 -0 noText",
            "M caf\u{e9}<- +1 -0 @@ -1 +1,2 @@| x|+y|",
            "A empty new<- +0 -0 noText",
            "D gone<- +0 -1 @@ -1 +0,0 @@|-only here|",
            "R to b<-moved +0 -0 noText",
        ]
    );
}

/// Azure DevOps has no patches: they are made from the two contents.
#[tokio::test]
async fn azure_contents_are_compared_here() {
    let (service, seen) = fake(Arc::new(|request| {
        let repo = "/azure/org/proj/_apis/git/repositories/app";
        let at = request.path.strip_prefix(repo).unwrap_or_default();
        let entry = |kind: &str, path: &str, old: Value, new: Value| {
            json!({"changeType": kind, "item": {"path": path, "objectId": new, "originalObjectId": old}})
        };
        let value = match at {
            "/pullrequests/7/iterations" => json!({"value": [
                {"id": 1, "sourceRefCommit": {"commitId": "old"}},
                {"id": 2, "sourceRefCommit": {"commitId": "abc"}}]}),
            "/pullrequests/7/iterations/2/changes" if request.query.contains("skip=0") => {
                let mut renamed = entry("edit, rename", "/src/new.rs", json!("1"), json!("2"));
                renamed["originalPath"] = json!("/src/old.rs");
                json!({"nextSkip": 3, "changeEntries": [
                    renamed,
                    entry("add", "/../evil", Value::Null, json!("1")),
                    entry("delete", "/gone", json!("1"), Value::Null)]})
            }
            "/pullrequests/7/iterations/2/changes" => json!({"nextSkip": 0, "changeEntries": [
                entry("edit", "/unread", json!("1"), json!("missing")),
                entry("edit", "/no-id", Value::Null, json!("1")),
                entry("edit", "/mode", json!("1"), json!("1")),
                {"changeType": "add", "item": {"path": "/src", "isFolder": true}}]}),
            "/blobs/1" => json!("one"),
            "/blobs/2" => json!("two"),
            _ => return (404, json!({"message": "TF401019"})),
        };
        (200, value)
    }))
    .await;
    let url = "https://dev.azure.com/org/proj/_git/app/pullrequest/7";
    let answer = read(&service, url).await.unwrap();
    assert_eq!(answer["head"], "abc");
    let no_end = "\\ No newline at end of file|";
    assert_eq!(
        rows(&answer),
        [
            // The stand-in serves JSON, so the contents have their quotes.
            format!(
                "R src/new.rs<-src/old.rs +1 -1 @@ -1 +1 @@|-\"one\"|{no_end}+\"two\"|{no_end}"
            ),
            format!("A ../evil<- +1 -0 @@ -0,0 +1 @@|+\"one\"|{no_end}"),
            format!("D gone<- +0 -1 @@ -1 +0,0 @@|-\"one\"|{no_end}"),
            "M unread<- +? -? unread".into(),
            "M no-id<- +? -? unread".into(),
            "M mode<- +0 -0 noText".into(),
        ]
    );
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|s| s.method == "GET"));
}

#[test]
fn an_answer_stays_within_what_a_client_takes() {
    let patch = format!("@@ -1 +1 @@\n+{}\n", "\u{1}".repeat(150 * 1024));
    let one = &diff::parse(&format!(
        "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -0,0 +1 @@\n+x\n"
    ))[0];
    let mut files = vec![one.clone(); 8];
    files[0].patch = Some("x".repeat(2 * 1024 * 1024));
    for file in &mut files[1..7] {
        file.patch = Some(patch.clone());
    }
    diff::bound(&mut files);
    let kept: Vec<bool> = files.iter().map(|f| f.patch.is_some()).collect();
    // Six times as long as JSON: four fit, and the small one after them.
    assert_eq!(kept, [false, true, true, true, true, false, false, true]);
}

/// The user's own git settings neither hide a difference nor stop the rest.
#[tokio::test]
async fn contents_are_compared_the_same_on_every_computer() {
    let dir = tempfile::tempdir().unwrap();
    for (side, end) in [("a", "\r\n"), ("b", "\n")] {
        std::fs::create_dir(dir.path().join(side)).unwrap();
        std::fs::write(dir.path().join(side).join("0"), format!("x{end}")).unwrap();
    }
    let attributes = dir.path().join("attributes");
    std::fs::write(&attributes, "* text=auto\n").unwrap();
    let config = dir.path().join("config");
    git(
        dir.path(),
        &[
            "config",
            "--file",
            config.to_str().unwrap(),
            "core.attributesFile",
            attributes.to_str().unwrap(),
        ],
    );
    git(
        dir.path(),
        &[
            "config",
            "--file",
            config.to_str().unwrap(),
            "diff.orderFile",
            "nowhere",
        ],
    );
    let own = vec![("GIT_CONFIG_GLOBAL".to_owned(), config.display().to_string())];
    let patch = crate::services::workspace::git::TEST_GIT_ENV
        .scope(own, crate::services::workspace::git::compare(dir.path()))
        .await
        .unwrap();
    assert_eq!(diff::parse(&patch)[0].added, Some(1), "{patch}");
}
