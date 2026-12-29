use serde_json::json;
use workspacer_hub::services::workspace::file_search::Finder;
use workspacer_hub::services::workspace::search::{Collector, search};

#[test]
fn collector_preserves_every_submatch_and_reports_truncation_only_on_overflow() {
    let mut collector = Collector::new(std::env::temp_dir(), 2);
    let row = json!({"type":"match","data":{"path":{"text":"./file"},"lines":{"text":"  one one one\n"},"line_number":3,"submatches":[{"start":2},{"start":6},{"start":10}]}});
    assert!(collector.add(&row.to_string()));
    let result = collector.result();
    assert_eq!(result["truncated"], true);
    assert_eq!(
        result["results"][0]["matches"],
        json!([{"line":3,"column":3,"text":"one one one"},{"line":3,"column":7,"text":"one one one"}])
    );
}
#[tokio::test]
async fn live_search_obeys_ignore_rules_and_never_treats_query_as_a_flag() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir.path())
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(dir.path().join("visible.txt"), "--flag --flag\n").unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "--flag\n").unwrap();
    let result = search(json!({"cwd":dir.path(),"query":"--flag","maxResults":1}))
        .await
        .unwrap();
    assert_eq!(result["results"].as_array().unwrap().len(), 1);
    assert_eq!(result["truncated"], true);
    let absent = search(json!({"cwd":dir.path(),"query":"not found"}))
        .await
        .unwrap();
    assert_eq!(absent, json!({"results":[],"truncated":false}));
    std::fs::write(dir.path().join("many.txt"), "needle\n".repeat(500)).unwrap();
    let capped = search(json!({"cwd":dir.path(),"query":"needle","maxResults":10}))
        .await
        .unwrap();
    assert_eq!(capped["truncated"], true);
    assert_eq!(
        capped["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["matches"].as_array().unwrap().len())
            .sum::<usize>(),
        10
    );
}

#[test]
fn collector_retains_unicode_ascii_trim_defaults_and_malformed_output_refusal() {
    let root = std::env::temp_dir();
    for text in ["😀".repeat(400), format!("a{}", "😀".repeat(400))] {
        let mut collector = Collector::new(root.clone(), 10);
        collector.add(&json!({"type":"match","data":{"path":{"text":"unicode.txt"},"lines":{"text":format!(" \t{text}\r\n")},"line_number":1,"submatches":[]}}).to_string());
        let result = collector.result();
        let matched = &result["results"][0]["matches"][0];
        assert_eq!(matched["text"].as_str().unwrap().chars().count(), 300);
        assert!(matched["text"].as_str().unwrap().ends_with('😀'));
        assert_eq!(matched["column"], 1);
    }
    let row = json!({"type":"match","data":{"path":{"text":"plain"},"lines":{"text":" \u{feff}NEEDLE\u{85}\t\r\n"},"line_number":7,"submatches":[{"start":0}]}});
    let mut collector = Collector::new(root.clone(), 1);
    assert!(!collector.add(&row.to_string()));
    assert_eq!(
        collector.result()["results"][0]["matches"][0]["text"],
        "\u{feff}NEEDLE\u{85}"
    );
    for limit in [0, -1, -500] {
        let mut collector = Collector::new(root.clone(), limit);
        for _ in 0..500 {
            assert!(!collector.add(&row.to_string()));
        }
        assert!(collector.add(&row.to_string()));
        let result = collector.result();
        assert_eq!(
            result["results"][0]["matches"].as_array().unwrap().len(),
            500
        );
        assert_eq!(result["truncated"], true);
    }
    for (field, invalid) in [
        ("submatches", json!([{"start":u64::MAX}])),
        ("submatches", json!([{"start":i64::MAX}])),
        ("submatches", json!([{"start":"0"}])),
        ("submatches", json!([true])),
        ("line_number", json!("7")),
        ("lines", json!({"text":true})),
        ("lines", json!([])),
    ] {
        let mut bad = row.clone();
        bad["data"][field] = invalid;
        let mut collector = Collector::new(root.clone(), 10);
        assert!(!collector.add(&bad.to_string()));
        assert_eq!(collector.result(), json!({"results":[],"truncated":false}));
    }
}

#[tokio::test]
async fn empty_query_and_typed_flags_preserve_request_contract() {
    let dir = tempfile::tempdir().unwrap();
    for query in [json!(""), serde_json::Value::Null] {
        assert_eq!(
            search(json!({"cwd":dir.path(),"query":query}))
                .await
                .unwrap(),
            json!({"results":[],"truncated":false})
        );
    }
    for (key, bad) in [
        ("query", json!(false)),
        ("cwd", json!(42)),
        ("caseSensitive", json!("true")),
        ("wholeWord", json!(1)),
        ("regex", json!([])),
        ("maxResults", json!(1.5)),
    ] {
        let mut request = json!({"cwd":dir.path(),"query":""});
        request[key] = bad;
        assert!(search(request).await.is_err(), "{key}");
    }
    assert!(search(json!({"cwd":"relative","query":""})).await.is_err());
    assert!(search(json!([])).await.is_err());
    std::fs::write(
        dir.path().join("text.txt"),
        "Needle needle needles\na.b axb\n",
    )
    .unwrap();
    for (request, count) in [
        (json!({"query":"needle"}), 3),
        (json!({"query":"needle","wholeWord":true}), 2),
        (
            json!({"query":"needle","caseSensitive":true,"wholeWord":true}),
            1,
        ),
        (json!({"query":"a.b","regex":true}), 2),
        (json!({"query":"a.b"}), 1),
    ] {
        let mut request = request;
        request["cwd"] = json!(dir.path());
        let found = search(request).await.unwrap();
        assert_eq!(
            found["results"][0]["matches"].as_array().unwrap().len(),
            count
        );
    }
    assert!(
        search(json!({"cwd":dir.path(),"query":"[","regex":true}))
            .await
            .unwrap_err()
            .to_string()
            .contains("ripgrep failed")
    );
    std::fs::write(
        dir.path().join("minified.txt"),
        format!("{}NEEDLE{}\n", "x".repeat(200_000), "y".repeat(200_000)),
    )
    .unwrap();
    let found = search(json!({"cwd":dir.path(),"query":"NEEDLE","caseSensitive":true}))
        .await
        .unwrap();
    assert_eq!(found["results"][0]["matches"][0]["column"], 200_001);
    assert_eq!(
        found["results"][0]["matches"][0]["text"]
            .as_str()
            .unwrap()
            .len(),
        300
    );
}

fn git(root: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn write(root: &std::path::Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

async fn found(cwd: &std::path::Path, query: &str) -> Vec<String> {
    let reply = Finder::default()
        .find(json!({"cwd": cwd, "query": query, "limit": 100}))
        .await
        .unwrap();
    let mut paths: Vec<String> = reply["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_owned())
        .collect();
    paths.sort();
    paths
}

/// The finder lists what Git does: ignore files at every level,
/// `.git/info/exclude`, files tracked in spite of a rule, new files; from the
/// top, from a folder inside and from a worktree inside an ignored folder.
#[tokio::test]
async fn files_are_found_by_git_s_rules_without_ripgrep() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    git(root, &["init", "--quiet"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    write(root, ".gitignore", "*.log\n/build/\n/trees/\n");
    write(root, "web/.gitignore", "dist/\n!keep.log\n");
    std::fs::create_dir_all(root.join(".git/info")).unwrap();
    std::fs::write(root.join(".git/info/exclude"), "private.txt\n").unwrap();
    for path in [
        "a.log",
        "forced.log",
        "build/out.txt",
        "web/dist/bundle.js",
        "web/keep.log",
        "web/src/été page.tsx",
        "web/private.txt",
        ".github/workflows/ci.yml",
        "new.txt",
    ] {
        write(root, path, "x");
    }
    git(root, &["add", "-A"]);
    git(root, &["add", "--force", "forced.log"]);
    git(root, &["commit", "--quiet", "-m", "one"]);
    write(root, "web/untracked.txt", "x");
    git(root, &["worktree", "add", "--quiet", "trees/one"]);

    let listed = |cwd: &std::path::Path| {
        let text = git(
            cwd,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        );
        let mut paths: Vec<String> = text
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
        paths.sort();
        paths
    };
    let all = listed(root);
    assert!(all.contains(&"forced.log".into()) && all.contains(&"web/keep.log".into()));
    assert!(all.contains(&"web/untracked.txt".into()));
    for cwd in ["", "web", "trees/one"] {
        let cwd = root.join(cwd);
        assert_eq!(found(&cwd, "").await, listed(&cwd), "{}", cwd.display());
    }
    assert_eq!(found(root, "page été").await, ["web/src/été page.tsx"]);

    let reply = Finder::default()
        .find(json!({"cwd": root, "query": "txt", "limit": 1}))
        .await
        .unwrap();
    assert_eq!(reply["files"].as_array().unwrap().len(), 1);
    assert_eq!(reply["more"], true);
    assert_eq!(reply["truncated"], false);
}

/// Links to folders are not walked (a loop, or the way out of the project);
/// a link to a file is a file, and a pipe is none.
#[cfg(unix)]
#[tokio::test]
async fn the_finder_stays_in_the_folder_and_skips_odd_files() {
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.txt", "x");
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    write(root, "src/a.txt", "x");
    std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
    std::os::unix::fs::symlink(root, root.join("src/loop")).unwrap();
    std::os::unix::fs::symlink("src/a.txt", root.join("link.txt")).unwrap();
    std::os::unix::fs::symlink("nowhere", root.join("dangling.txt")).unwrap();
    std::fs::write(root.join("two\nlines.txt"), "x").unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(root.join("pipe"))
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(found(root, "").await, ["link.txt", "src/a.txt"]);
}

#[tokio::test]
async fn the_finder_refuses_what_it_cannot_use() {
    let directory = tempfile::tempdir().unwrap();
    let finder = Finder::default();
    write(directory.path(), "a.txt", "x");
    for params in [
        json!({}),
        // There from here, but not a full path.
        json!({"cwd": "src"}),
        json!({"cwd": directory.path().join("missing")}),
        json!({"cwd": directory.path().join("a.txt")}),
        json!({"cwd": directory.path(), "query": 3}),
        json!({"cwd": directory.path(), "limit": 0}),
        json!({"cwd": directory.path(), "limit": "ten"}),
    ] {
        assert!(finder.find(params.clone()).await.is_err(), "{params}");
    }
}
