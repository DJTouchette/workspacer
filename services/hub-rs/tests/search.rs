use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use workspacer_hub::services::workspace::{file_search::Finder, search::search};

fn git_init(dir: &Path) {
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(dir)
            .status()
            .unwrap()
            .success()
    );
}

async fn found(dir: &Path, mut request: Value) -> Value {
    request["cwd"] = json!(dir);
    search(request).await.unwrap()
}

fn matches(reply: &Value) -> Vec<&Value> {
    reply["results"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|file| file["matches"].as_array().unwrap())
        .collect()
}

/// The files of a reply, by their path in the project.
fn files(reply: &Value) -> Vec<String> {
    reply["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().replace('\\', "/"))
        .collect()
}

/// The characters of a match's preview its marks name.
fn marked(found: &Value) -> String {
    let at = |key: &str| found[key].as_u64().unwrap() as usize;
    let preview: Vec<char> = found["preview"].as_str().unwrap().chars().collect();
    preview[at("start")..at("end")].iter().collect()
}

#[tokio::test]
async fn every_match_on_a_line_is_reported_with_the_shape_agents_read() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    let file = dir.path().join("src").join("file");
    std::fs::write(&file, "\n\n  one one one\n").unwrap();
    let reply = found(dir.path(), json!({"query":"one","maxResults":2})).await;
    assert_eq!(reply["truncated"], true);
    assert_eq!(
        Path::new(reply["results"][0]["file"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        file.canonicalize().unwrap()
    );
    assert_eq!(files(&reply), ["src/file"]);
    assert_eq!(
        reply["results"][0]["matches"],
        json!([{"line":3,"column":3,"text":"one one one"},{"line":3,"column":7,"text":"one one one"}])
    );
    let exact = found(dir.path(), json!({"query":"one","maxResults":3})).await;
    assert_eq!(
        (matches(&exact).len(), &exact["truncated"]),
        (3, &json!(false))
    );
    assert!(exact.get("timedOut").is_none());
}

#[tokio::test]
async fn live_search_obeys_ignore_rules_and_never_treats_query_as_a_flag() {
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(dir.path().join("visible.txt"), "--flag --flag\n").unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "--flag\n").unwrap();
    std::fs::write(dir.path().join(".hidden"), "--flag\n").unwrap();
    std::fs::write(dir.path().join("binary"), "--flag\0--flag\n").unwrap();
    let result = found(dir.path(), json!({"query":"--flag","maxResults":1})).await;
    assert_eq!(files(&result), ["visible.txt"]);
    assert_eq!(result["truncated"], true);
    let absent = found(dir.path(), json!({"query":"not found"})).await;
    assert_eq!(absent, json!({"results":[],"truncated":false}));
    std::fs::write(dir.path().join("many.txt"), "needle\n".repeat(500)).unwrap();
    let capped = found(dir.path(), json!({"query":"needle","maxResults":10})).await;
    assert_eq!(capped["truncated"], true);
    assert_eq!(matches(&capped).len(), 10);
}

#[tokio::test]
async fn hidden_and_ignored_files_are_searched_when_asked_but_never_gits_own() {
    let dir = tempfile::tempdir().unwrap();
    git_init(dir.path());
    std::fs::create_dir_all(dir.path().join("sub/.git")).unwrap();
    for (name, text) in [
        (".gitignore", "build\n"),
        // An ignore file cannot bring git's own folder back.
        (".ignore", "!.git\n!.git/**\n"),
        ("build", "needle\n"),
        ("b.txt", "needle\n"),
        ("a.txt", "needle\n"),
        (".env", "needle\n"),
        (".git/config", "needle\n"),
        ("sub/.git/config", "needle\n"),
    ] {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    for (request, expected) in [
        (json!({"query":"needle"}), vec!["a.txt", "b.txt"]),
        (
            json!({"query":"needle","includeHidden":true}),
            vec![".env", "a.txt", "b.txt"],
        ),
        (
            json!({"query":"needle","includeHidden":true,"includeIgnored":true}),
            vec![".env", "a.txt", "b.txt", "build"],
        ),
    ] {
        assert_eq!(files(&found(dir.path(), request).await), expected);
    }
}

#[tokio::test]
async fn text_keeps_its_length_and_only_its_ascii_blanks_go() {
    let dir = tempfile::tempdir().unwrap();
    let long = format!("a{}", "😀".repeat(400));
    std::fs::write(
        dir.path().join("a"),
        format!(" \t{long}\r\n \u{feff}NEEDLE\u{85}\t\r\n"),
    )
    .unwrap();
    let reply = found(dir.path(), json!({"query":"a😀","maxResults":-1})).await;
    let text = matches(&reply)[0]["text"].as_str().unwrap();
    assert_eq!(text.chars().count(), 300);
    assert!(text.ends_with('😀'));
    let reply = found(dir.path(), json!({"query":"NEEDLE"})).await;
    assert_eq!(matches(&reply)[0]["text"], "\u{feff}NEEDLE\u{85}");
    std::fs::write(dir.path().join("many"), "row\n".repeat(501)).unwrap();
    for limit in [0, -1, -500] {
        let reply = found(dir.path(), json!({"query":"row","maxResults":limit})).await;
        assert_eq!(matches(&reply).len(), 500);
        assert_eq!(reply["truncated"], true);
    }
}

#[tokio::test]
async fn previews_mark_the_match_in_indented_long_and_non_ascii_lines() {
    let dir = tempfile::tempdir().unwrap();
    let write = |text: &[u8]| std::fs::write(dir.path().join("a"), text).unwrap();
    let ask = |query: &str| json!({"query":query,"preview":true});

    // Bytes, characters and the trimmed text all count differently here.
    write("\t\té😀 café Straße café\n".as_bytes());
    let reply = found(dir.path(), ask("café")).await;
    let rows = matches(&reply);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (&rows[0]["column"], &rows[0]["character"]),
        (&json!(10), &json!(6))
    );
    assert_eq!(rows[0]["preview"], "é😀 café Straße café");
    assert_eq!((&rows[0]["start"], &rows[0]["end"]), (&json!(3), &json!(7)));
    assert_eq!(
        (marked(rows[0]), marked(rows[1])),
        ("café".into(), "café".into())
    );

    // A minified line: every preview is short and holds its match.
    let gap = "é".repeat(5_000);
    write(format!("  {gap}NEEDLE NEEDLE{gap}NEEDLE\n").as_bytes());
    let reply = found(dir.path(), ask("NEEDLE")).await;
    let rows = matches(&reply);
    assert_eq!(rows.len(), 3);
    for row in &rows {
        assert_eq!(marked(row), "NEEDLE");
        assert!(row["preview"].as_str().unwrap().chars().count() <= 242);
        assert!(row["preview"].as_str().unwrap().starts_with('…'));
    }
    assert_eq!(rows[0]["preview"], rows[1]["preview"], "one cut holds both");
    assert!(rows[0]["preview"].as_str().unwrap().ends_with('…'));
    assert!(!rows[2]["preview"].as_str().unwrap().ends_with('…'));
    assert_eq!(rows[2]["character"], 3 + 5_000 + 13 + 5_000);

    // A match longer than a preview is marked as far as it is shown.
    let reply = found(
        dir.path(),
        json!({"query":"é+","regex":true,"preview":true}),
    )
    .await;
    assert_eq!(marked(matches(&reply)[0]).chars().count(), 240);

    // Matching the indentation shows it.
    write(b"    x\n");
    let reply = found(dir.path(), ask("  ")).await;
    assert_eq!(matches(&reply)[0]["preview"], "    x");

    // Text that is not UTF-8 reads with replacement characters.
    write(b"\xfd\xff caf\xe9 needle \xff\n");
    let reply = found(dir.path(), ask("needle")).await;
    assert_eq!(marked(matches(&reply)[0]), "needle");
    // UTF-16, as some Windows tools write it.
    let utf16: Vec<u8> = "\u{feff}x needle\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    write(&utf16);
    let reply = found(dir.path(), ask("needle")).await;
    assert_eq!(marked(matches(&reply)[0]), "needle");
}

#[tokio::test]
async fn empty_query_and_typed_flags_preserve_request_contract() {
    let dir = tempfile::tempdir().unwrap();
    for query in [json!(""), Value::Null] {
        assert_eq!(
            found(dir.path(), json!({"query":query})).await,
            json!({"results":[],"truncated":false})
        );
    }
    for (key, bad) in [
        ("query", json!(false)),
        ("cwd", json!(42)),
        ("caseSensitive", json!("true")),
        ("ignoreCase", json!("true")),
        ("wholeWord", json!(1)),
        ("regex", json!([])),
        ("preview", json!(1)),
        ("includeHidden", json!(1)),
        ("includeIgnored", json!(1)),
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
        (json!({"query":"Needle"}), 1),
        (json!({"query":"Needle","ignoreCase":true}), 3),
        (json!({"query":"needle","wholeWord":true}), 2),
        (
            json!({"query":"needle","caseSensitive":true,"wholeWord":true}),
            1,
        ),
        (json!({"query":"a.b","regex":true}), 2),
        (json!({"query":"a.b"}), 1),
    ] {
        assert_eq!(matches(&found(dir.path(), request).await).len(), count);
    }
    std::fs::write(
        dir.path().join("minified.txt"),
        format!("{}NEEDLE{}\n", "x".repeat(200_000), "y".repeat(200_000)),
    )
    .unwrap();
    let reply = found(dir.path(), json!({"query":"NEEDLE","caseSensitive":true})).await;
    assert_eq!(matches(&reply)[0]["column"], 200_001);
    assert_eq!(matches(&reply)[0]["text"].as_str().unwrap().len(), 300);
}

#[tokio::test]
async fn a_pattern_that_cannot_be_searched_says_why() {
    let dir = tempfile::tempdir().unwrap();
    for (request, reason) in [
        (
            json!({"query":"[","regex":true}),
            "Not a valid regular expression: unclosed character class",
        ),
        (
            json!({"query":"(","regex":true}),
            "Not a valid regular expression: unclosed group",
        ),
        (
            json!({"query":"(\\w{900}){900}","regex":true}),
            "That regular expression is too large.",
        ),
        (
            json!({"query":"a\nb"}),
            "A search looks at one line at a time, so it can’t contain a line break.",
        ),
    ] {
        let mut request = request;
        request["cwd"] = json!(dir.path());
        assert_eq!(search(request).await.unwrap_err().to_string(), reason);
    }
}

/// Says when a handler ends, and whether it was let run to its end.
struct Ends(&'static str, tokio::sync::mpsc::UnboundedSender<String>);
impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.1.send(format!("{} ended", self.0));
    }
}

/// A search is stopped with its call; any other work, which may be a write,
/// is not. The handlers here say when they start and end, so nothing depends
/// on how fast the machine is.
#[tokio::test]
async fn only_a_search_is_stopped_when_nobody_waits_for_it() {
    use workspacer_hub::{Hub, Options, protocol::Frame};
    const WRITE: &str = "fixture.write";
    for ending in ["cancelled", "disconnected", "expired"] {
        let (say, mut said) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let handler = |name: &'static str| {
            let (say, release) = (say.clone(), release.clone());
            move |_, _| {
                let (say, release) = (say.clone(), release.clone());
                async move {
                    let _ends = Ends(name, say.clone());
                    say.send(format!("{name} began")).unwrap();
                    release.notified().await;
                    say.send(format!("{name} finished")).unwrap();
                    Ok(Value::Null)
                }
            }
        };
        let mut options = Options::default()
            .handler("search.project", handler("search"))
            .handler(WRITE, handler("write"));
        if ending == "expired" {
            options.call_timeout = Duration::from_millis(100);
        }
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let mut next = async || {
            tokio::time::timeout(Duration::from_secs(30), said.recv())
                .await
                .expect("a handler said nothing")
                .unwrap()
        };
        let mut client = hub.handle().connect().await.unwrap();
        let send = |client: &workspacer_hub::Connection, op: &str, method: &str| {
            let frame = Frame {
                id: method.into(),
                method: method.into(),
                ..Frame::op(op)
            };
            client.send(frame).unwrap();
        };
        if ending == "expired" {
            send(&client, "call", "search.project");
            assert_eq!(next().await, "search began");
            assert_eq!(next().await, "search ended");
            loop {
                let frame = tokio::time::timeout(Duration::from_secs(30), client.recv());
                let frame = frame.await.unwrap().unwrap();
                if frame.id == "search.project" {
                    assert_eq!(frame.op, "error");
                    break;
                }
            }
            hub.shutdown().unwrap();
            continue;
        }
        send(&client, "call", WRITE);
        assert_eq!(next().await, "write began");
        send(&client, "call", "search.project");
        assert_eq!(next().await, "search began");
        if ending == "cancelled" {
            // In this order: once the search has ended, the hub has dealt
            // with the write's cancel too.
            send(&client, "cancel", WRITE);
            send(&client, "cancel", "search.project");
        } else {
            drop(client);
        }
        assert_eq!(next().await, "search ended", "{ending}");
        release.notify_one();
        assert_eq!(next().await, "write finished", "{ending}");
        assert_eq!(next().await, "write ended");
        hub.shutdown().unwrap();
    }
}

#[tokio::test]
async fn a_file_with_a_line_too_long_to_search_is_counted_not_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: usize| {
        let text = format!("needle first\n{}needle", "x".repeat(bytes));
        std::fs::write(dir.path().join(name), text).unwrap();
    };
    // A big bundle on one line is searched all the same.
    write("bundle.js", 1_500_000);
    let reply = found(dir.path(), json!({"query":"needle"})).await;
    assert_eq!(matches(&reply).len(), 2);
    assert_eq!(reply["skipped"], Value::Null);
    write("data.json", 5_000_000);
    let reply = found(dir.path(), json!({"query":"needle"})).await;
    assert_eq!(matches(&reply).len(), 3, "what came before the line counts");
    assert_eq!(reply["skipped"], 1);
}

#[cfg(unix)]
#[tokio::test]
async fn links_out_of_the_project_are_not_followed_and_a_linked_project_is_searched() {
    use std::os::unix::fs::symlink;
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "needle").unwrap();
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("own.txt"), "needle").unwrap();
    symlink(outside.path(), project.join("folder")).unwrap();
    symlink(outside.path().join("secret.txt"), project.join("file.txt")).unwrap();
    let link = home.path().join("link");
    symlink(&project, &link).unwrap();
    for root in [&project, &link] {
        let all = json!({"query":"needle","includeHidden":true,"includeIgnored":true});
        let reply = found(root, all).await;
        assert_eq!(files(&reply), ["own.txt"]);
        // Files are named where they really are.
        let file = project.canonicalize().unwrap().join("own.txt");
        assert_eq!(reply["results"][0]["file"], json!(file));
    }
}

/// Runs itself again in another folder, with a global ignore file of its own:
/// both belong to the process.
#[tokio::test]
async fn a_persons_own_ignore_file_counts_from_the_project() {
    const CHILD: &str = "WKS_TEST_IGNORE_PROJECT";
    if let Some(project) = std::env::var_os(CHILD) {
        let reply = found(Path::new(&project), json!({"query":"needle"})).await;
        assert_eq!(files(&reply), ["sub/build.log"]);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (project, config) = (dir.path().join("project"), dir.path().join("config"));
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::create_dir_all(config.join("git")).unwrap();
    std::fs::write(config.join("git/ignore"), "/build.log\n").unwrap();
    git_init(&project);
    for name in ["build.log", "sub/build.log"] {
        std::fs::write(project.join(name), "needle").unwrap();
    }
    let ran = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "search::a_persons_own_ignore_file_counts_from_the_project",
        ])
        .env(CHILD, &project)
        .env("XDG_CONFIG_HOME", &config)
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success() && said.contains("1 passed"), "{said}");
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

async fn names(cwd: &std::path::Path, query: &str) -> Vec<String> {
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
        assert_eq!(names(&cwd, "").await, listed(&cwd), "{}", cwd.display());
    }
    assert_eq!(names(root, "page été").await, ["web/src/été page.tsx"]);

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
    assert_eq!(names(root, "").await, ["link.txt", "src/a.txt"]);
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
