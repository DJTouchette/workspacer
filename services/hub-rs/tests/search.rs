use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use workspacer_hub::services::workspace::search::search;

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

/// A line of a and b in no order: a pattern that repeats itself over it has
/// nothing it can learn from what came before.
fn mixed(length: usize) -> String {
    let mut seed = 1u32;
    (0..length)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if seed >> 31 == 0 { 'a' } else { 'b' }
        })
        .collect()
}

/// One line no search gets through quickly, in very many files (all links to
/// a few): it would run into its deadline, and can stop between any two.
const SLOW: &str = "[ab]*a[ab]{900}c";
fn slow_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let line = mixed(6_000);
    for folder in 0..60 {
        let folder = dir.path().join(folder.to_string());
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("0"), &line).unwrap();
        for n in 1..1_000 {
            std::fs::hard_link(folder.join("0"), folder.join(n.to_string())).unwrap();
        }
    }
    dir
}

/// A search that has to wait for its turn, or not.
async fn has_room(hub: &workspacer_hub::client::Client, dir: &Path, within: u64) -> bool {
    let request = json!({"cwd":dir,"query":"needle"});
    let within = Duration::from_secs(within);
    hub.call_with_timeout("search.project", request, within)
        .await
        .is_ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_nobody_waits_for_stops_and_makes_room_for_others() {
    use workspacer_hub::{Hub, Options, client::Client};
    let slow = slow_project();
    let small = tempfile::tempdir().unwrap();
    let request = json!({"cwd":slow.path(),"query":SLOW,"regex":true});
    for ending in ["cancelled", "disconnected", "expired"] {
        let mut options = Options::default().handler("search.project", |_, p| search(p));
        if ending == "expired" {
            options.call_timeout = Duration::from_secs(4);
        }
        let hub = Hub::start(options).unwrap();
        hub.ready().await.unwrap();
        let caller = Arc::new(Client::connect(&hub.handle()).await.unwrap());
        let other = Client::connect(&hub.handle()).await.unwrap();
        // As many as may run at once.
        let mut waiting = tokio::task::JoinSet::new();
        for _ in 0..4 {
            let (caller, request) = (caller.clone(), request.clone());
            waiting.spawn(async move { caller.call("search.project", request).await });
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!has_room(&other, small.path(), 1).await, "all four run");
        match ending {
            "cancelled" => waiting.abort_all(),
            "disconnected" => {
                // The connection goes with its last user.
                drop(caller);
                waiting.abort_all();
            }
            _ => {
                let answer = waiting.join_next().await.unwrap().unwrap();
                assert!(answer.unwrap_err().to_string().contains("timed out"));
            }
        }
        // Left alone they would hold every place until their fifteen seconds
        // are over.
        assert!(has_room(&other, small.path(), 8).await, "{ending}");
        hub.shutdown().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_gives_its_place_back_however_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), "needle").unwrap();
    for _ in 0..6 {
        assert_eq!(
            matches(&found(dir.path(), json!({"query":"needle"})).await).len(),
            1
        );
        let wrong = json!({"cwd":dir.path(),"query":"(","regex":true});
        assert!(search(wrong).await.is_err());
        let gone = json!({"cwd":dir.path().join("gone"),"query":"needle"});
        assert!(search(gone).await.is_err());
        let dropped = search(json!({"cwd":dir.path(),"query":"needle"}));
        let _ = tokio::time::timeout(Duration::from_micros(200), dropped).await;
    }
    let again = found(dir.path(), json!({"query":"needle"}));
    let again = tokio::time::timeout(Duration::from_secs(5), again).await;
    assert_eq!(matches(&again.unwrap()).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_pattern_on_one_long_line_does_not_hold_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "ab ".repeat(50) + "c\n").unwrap();
    std::fs::write(dir.path().join("long.txt"), mixed(2_000_000)).unwrap();
    let started = std::time::Instant::now();
    let request = json!({"query":"[ab]*a[ab]{2000}c|b c$","regex":true});
    let reply = found(dir.path(), request).await;
    assert!(
        started.elapsed() < Duration::from_secs(17),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(files(&reply), ["a.txt"], "what it had found is not lost");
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
