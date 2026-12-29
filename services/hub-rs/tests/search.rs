use serde_json::{Value, json};
use std::path::Path;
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
