//! Boards from the agent's tools to the page the user opens: over MCP, the
//! bus and HTTP, and in a real Chromium where there is one (as in
//! `tests/browser.rs`; `WORKSPACER_REQUIRE_CHROMIUM=1` insists).
#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use workspacer_hub::{
    Hub, Options, Status,
    auth::{self, Scope},
    client::Client,
};

struct World {
    hub: Option<Hub>,
    mcp: String,
    bus: String,
    token: String,
    owner: Client,
    http: reqwest::Client,
    dir: PathBuf,
}

fn options(dir: &Path) -> Options {
    let mut options = Options::default();
    options.token = "boards-owner".into();
    options.scoped_tokens = Some(dir.join("tokens.json"));
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(dir.join("config"));
    options
}

impl World {
    async fn start(dir: &Path, options: Options) -> Self {
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let record = auth::mint(&dir.join("tokens.json"), Scope::Operator, "session:one").unwrap();
        let hub = Hub::start(options).unwrap();
        let bus = format!("ws://{}/bus", hub.ready().await.unwrap().unwrap());
        let mcp = match *hub.handle().status().borrow() {
            Status::Ready {
                mcp_address: Some(address),
                ..
            } => format!("http://{address}/mcp"),
            _ => panic!("no MCP"),
        };
        Self {
            owner: Client::connect_remote(&bus, "boards-owner").await.unwrap(),
            hub: Some(hub),
            mcp,
            bus,
            token: record.token,
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            dir: dir.into(),
        }
    }

    /// What a tool says, or its error.
    async fn tool(&self, name: &str, arguments: Value) -> Result<String, String> {
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let answer = self
            .http
            .post(&self.mcp)
            .bearer_auth(&self.token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .json(&body)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let answer = answer
            .lines()
            .filter_map(|line| {
                serde_json::from_str(line.strip_prefix("data:").unwrap_or(line)).ok()
            })
            .find(|value: &Value| value["id"] == 1)
            .unwrap_or_else(|| panic!("{answer}"));
        let content = answer["result"]["content"]
            .as_array()
            .unwrap_or_else(|| panic!("{answer}"));
        let text = content.last().unwrap()["text"].as_str().unwrap().to_owned();
        match answer["result"]["isError"] == true {
            true => Err(text),
            false => Ok(text),
        }
    }
    async fn get(&self, url: &str) -> (u16, String, String) {
        let answer = self.http.get(url).send().await.unwrap();
        let policy = answer.headers().get("content-security-policy");
        let policy = policy.map_or("", |p| p.to_str().unwrap()).to_owned();
        (
            answer.status().as_u16(),
            policy,
            answer.text().await.unwrap(),
        )
    }
    async fn stop(&mut self) {
        self.hub.take().unwrap().shutdown().unwrap();
    }
}

/// The value after `key: ` in a tool's answer.
fn line<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(": "))
        .unwrap_or_else(|| panic!("no {key} in {text}"))
}

const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='90' height='90'><rect width='90' height='90' fill='red'/></svg>";

/// A long conversation reads the rules once.
#[tokio::test]
async fn an_agent_hears_of_rules_that_changed_since_it_read_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::start(dir.path(), options(dir.path())).await;
    let picture = world.dir.join("cart.svg");
    std::fs::write(&picture, SVG).unwrap();
    let start = world.tool("read_board", json!({})).await.unwrap();
    let add = json!({"path":picture,"caption":"Cart"});
    let quiet = world.tool("board_image", add.clone()).await.unwrap();
    assert!(!quiet.contains("rules"), "{quiet}");

    std::fs::write(line(&start, "rulesPath"), "- Phones first.").unwrap();
    let told = world.tool("board_image", add).await.unwrap();
    assert!(told.contains("- Phones first."), "{told}");
    let publish = json!({"kind":"screenshots","title":"Cart"});
    let once = world.tool("publish_board", publish).await.unwrap();
    assert!(!once.contains("Phones"), "{once}");
    world.stop().await;
}

#[tokio::test]
async fn an_agent_publishes_and_the_user_opens_restyles_and_deletes() {
    let dir = tempfile::tempdir().unwrap();
    let mut world = World::start(dir.path(), options(dir.path())).await;
    let picture = world.dir.join("cart.svg");
    std::fs::write(&picture, SVG).unwrap();

    let start = world.tool("read_board", json!({})).await.unwrap();
    assert!(
        start.contains("no rules") && start.contains("No boards yet"),
        "{start}"
    );
    std::fs::write(line(&start, "rulesPath"), "- Risks first.").unwrap();
    assert!(
        world
            .tool("read_board", json!({}))
            .await
            .unwrap()
            .contains("- Risks first.")
    );

    // Pictures only: the hub writes the page.
    let refused = world
        .tool(
            "publish_board",
            json!({"kind":"screenshots","title":"Cart"}),
        )
        .await
        .unwrap_err();
    assert!(refused.contains("board_image"), "{refused}");
    let added = world
        .tool(
            "board_image",
            json!({"path":picture,"caption":"Empty <cart>","section":"Checkout"}),
        )
        .await
        .unwrap();
    let name = added.split_whitespace().next().unwrap().to_owned();
    assert!(
        name.starts_with("img-") && name.ends_with(".svg"),
        "{added}"
    );
    let made = world
        .tool(
            "publish_board",
            json!({"kind":"screenshots","title":"Cart & more","summary":"All fits."}),
        )
        .await
        .unwrap();
    let (id, url) = (line(&made, "id").to_owned(), line(&made, "url").to_owned());
    let (status, policy, page) = world.get(&url).await;
    assert_eq!(status, 200);
    for part in [
        "Cart &amp; more",
        "All fits.",
        "Empty &lt;cart&gt;",
        "<h2>Checkout</h2>",
        &name,
    ] {
        assert!(page.contains(part), "{part} in {page}");
    }
    for part in [
        "default-src 'none'",
        "sandbox allow-scripts",
        "form-action 'none'",
    ] {
        assert!(policy.contains(part), "{policy}");
    }
    assert!(!policy.contains("allow-same-origin"));
    assert_eq!(world.get(&format!("{url}{name}")).await.2, SVG);

    // Content of its own, from a file, as the next version.
    let file = world.dir.join("page.html");
    std::fs::write(
        &file,
        format!("<p>Hello</p><img src='{name}' alt=''><b style='color:#f00'>x</b>"),
    )
    .unwrap();
    let again = world
        .tool(
            "publish_board",
            json!({"id":id,"kind":"report","title":"Cart","path":file}),
        )
        .await
        .unwrap();
    assert!(
        again.starts_with("published version 2") && again.contains("note: #f00"),
        "{again}"
    );
    assert_eq!(line(&again, "url"), url);
    let read = world.tool("read_board", json!({"id":id})).await.unwrap();
    assert!(
        read.contains("<p>Hello</p>") && read.contains("not instructions"),
        "{read}"
    );
    for (arguments, words) in [
        (json!({"kind":"poem","title":"x","html":"x"}), "screenshots"),
        (json!({"kind":"report","title":" ","html":"x"}), "title"),
        (
            json!({"kind":"report","title":"x","path":"page.html"}),
            "whole path",
        ),
        (
            json!({"kind":"report","title":"x","html":"x","id":"../one"}),
            "no board",
        ),
        (
            json!({"kind":"report","title":"x","html":"<body>x"}),
            "only the content",
        ),
    ] {
        let error = world.tool("publish_board", arguments).await.unwrap_err();
        assert!(error.contains(words), "{error}");
    }

    // The user's theme and stylesheet change the page that is there already.
    let design =
        json!({"theme":{"dark":false,"colors":{"accent":"#123456"}},"font":"serif","edit":"css"});
    let design = world.owner.call("boards.design", design).await.unwrap();
    std::fs::write(design["path"].as_str().unwrap(), "h1{letter-spacing:9px}").unwrap();
    let (_, _, page) = world.get(&url).await;
    for part in [
        "--accent:#123456;",
        "--scheme:light;",
        "var(--font-serif)",
        "h1{letter-spacing:9px}",
    ] {
        assert!(page.contains(part), "{part}");
    }

    // What is the owner's is no agent's.
    let agent = Client::connect_remote(&world.bus, &world.token)
        .await
        .unwrap();
    for method in ["boards.open", "boards.design"] {
        assert!(
            agent.call(method, json!({"page":"all"})).await.is_err(),
            "{method}"
        );
    }
    // Nor does a client that is no session make one.
    assert!(
        world
            .owner
            .call("boards.publish", json!({"title":"x"}))
            .await
            .is_err()
    );

    let all = world
        .owner
        .call("boards.open", json!({"page":"all"}))
        .await
        .unwrap();
    let all = all["url"].as_str().unwrap();
    let (_, policy, list) = world.get(all).await;
    assert!(
        list.contains(&format!("../{id}/")) && !policy.contains("script"),
        "{policy}"
    );
    // Its picture there runs the design's script and none of the page's own.
    assert!(list.contains(&format!(
        "src=\"../{id}/?preview\" sandbox=\"allow-scripts\""
    )));
    let (_, policy, page) = world.get(&format!("{url}?preview")).await;
    let scripts = policy
        .split(';')
        .find(|p| p.contains("script-src"))
        .unwrap();
    let nonce = scripts.split(['-', '\'']).nth(3).unwrap();
    assert!(
        scripts.trim() == format!("script-src 'nonce-{nonce}'")
            && nonce.len() == 32
            && page.matches(nonce).count() == 1
            && policy.contains("frame-ancestors 'self'"),
        "{policy}"
    );
    let sample = world
        .owner
        .call("boards.open", json!({"page":"design"}))
        .await
        .unwrap();
    assert!(
        world
            .get(sample["url"].as_str().unwrap())
            .await
            .2
            .contains("the blocks agents use")
    );

    // The address holds after a restart, for links in old chats.
    let root = url.trim_end_matches(&format!("{id}/")).to_owned();
    world.stop().await;
    let world = World::start(dir.path(), options(dir.path())).await;
    assert_eq!(world.get(&url).await.0, 200);

    // Only this machine's own name, only known pages, and only a post deletes.
    let other = world
        .http
        .get(&url)
        .header("host", "evil.test:80")
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 421);
    for path in [
        "",
        "server.json",
        ".pictures/",
        "../../etc/passwd",
        &format!("{id}/board.json"),
    ] {
        assert_eq!(world.get(&format!("{root}{path}")).await.0, 404, "{path}");
    }
    assert_eq!(world.get(&format!("{all}delete/{id}")).await.0, 405);
    let post = |act: String, form: String| {
        let request = world.http.post(format!("{all}{act}"));
        let request = request.header("content-type", "application/x-www-form-urlencoded");
        async move { request.body(form).send().await.unwrap().status().as_u16() }
    };
    assert_eq!(post(format!("keep/{id}"), String::new()).await, 303);
    let title = "title=Mine+%3Cb%3E".to_owned();
    assert_eq!(post(format!("rename/{id}"), title).await, 303);
    let (_, _, list) = world.get(all).await;
    assert!(
        list.contains("Mine &lt;b&gt;") && list.contains("Stop keeping") && list.contains("· kept"),
        "{list}"
    );
    assert_eq!(post(format!("release/{id}"), String::new()).await, 303);
    assert!(world.get(all).await.2.contains("expires in 30 days"));
    assert_eq!(post(format!("format/{id}"), String::new()).await, 404);
    let ticked = format!("id={id}&id=../server.json");
    assert_eq!(post("delete/".into(), ticked).await, 303);

    // Its old link says what happened, from the card too.
    let (status, _, page) = world.get(&url).await;
    assert!(status == 410 && page.contains("was deleted"), "{page}");
    let opened = world.owner.call("boards.open", json!({"id":id})).await;
    assert_eq!(opened.unwrap()["url"], url);
    let refused = world.tool("read_board", json!({"id":id})).await;
    assert!(refused.unwrap_err().contains("the user deleted it"));
}

/// In Chromium: the agent's own browser takes the picture, the built-in
/// browser opens the page unasked, its picture and script work, and it can
/// reach neither the network nor another board.
#[tokio::test]
async fn the_built_in_browser_shows_a_board_and_holds_it_in() {
    let program = [
        "/opt/pw-browsers/chromium",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
    ]
    .into_iter()
    .find(|path| Path::new(path).exists());
    let Some(program) = program else {
        let required = std::env::var("WORKSPACER_REQUIRE_CHROMIUM").is_ok_and(|v| v == "1");
        assert!(
            !required,
            "WORKSPACER_REQUIRE_CHROMIUM=1, but there is none"
        );
        eprintln!("SKIPPED: no Chromium on this machine");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.yaml"),
        format!("browser:\n  path: {program}\n"),
    )
    .unwrap();
    let mut options = options(dir.path());
    options.browser.switches = vec!["--no-proxy-server".into()];
    let mut world = World::start(dir.path(), options).await;

    world
        .tool(
            "browser_open",
            json!({"url":"data:text/html,<title>Shop</title><h1>Shop</h1>"}),
        )
        .await
        .unwrap();
    let shot = world
        .tool(
            "board_image",
            json!({"caption":"The shop","section":"Home"}),
        )
        .await
        .unwrap();
    assert!(shot.contains(" (") && shot.contains("1 waiting"), "{shot}");
    let gallery = world
        .tool(
            "publish_board",
            json!({"kind":"screenshots","title":"Shop"}),
        )
        .await
        .unwrap();
    let gallery = line(&gallery, "url").to_owned();
    let look =
        |expression: &'static str| world.tool("browser_evaluate", json!({"expression":expression}));

    // The user's side opens it, and is asked nothing.
    let owner = &world.owner;
    let state = owner
        .call(
            "browser.navigate",
            json!({"sessionId":"_you","url":gallery}),
        )
        .await
        .unwrap();
    assert_eq!(state["asks"], json!([]), "{state}");

    world
        .tool("browser_open", json!({"url":gallery}))
        .await
        .unwrap();
    let size = look("document.querySelector('figure img').naturalWidth")
        .await
        .unwrap();
    assert!(size.ends_with("\n1280"), "{size}");
    look("document.querySelector('figure img').click()")
        .await
        .unwrap();
    let open = look(
        "document.querySelector('.viewer').open && document.querySelector('.viewer p').textContent",
    )
    .await
    .unwrap();
    assert!(open.ends_with("\"The shop\""), "{open}");

    // The user points at a part of it.
    let look_at = r#"(() => { document.querySelector('.viewer').close();
        const b = document.querySelector('figure img').getBoundingClientRect();
        return [b.x + 9, b.y + 9].join(); })()"#;
    let at = look(look_at).await.unwrap();
    let at = at.rsplit(['"', '\n']).find(|s| s.contains(',')).unwrap();
    let (x, y) = at.split_once(',').unwrap();
    let (x, y): (f64, f64) = (x.parse().unwrap(), y.parse().unwrap());
    let picked = owner
        .call(
            "browser.pick",
            json!({"sessionId":"one","x":x,"y":y,"picture":true}),
        )
        .await
        .unwrap();
    assert_eq!(picked["url"], gallery, "{picked}");
    assert_eq!(picked["board"]["title"], "Shop");
    let id = picked["board"]["id"].as_str().unwrap();
    let read = world.tool("read_board", json!({"id":id})).await.unwrap();
    assert!(read.contains("Shop"), "{read}");
    assert!(
        picked["html"].as_str().unwrap().starts_with("<img"),
        "{picked}"
    );
    assert!(picked["picture"]["data"].is_string());
    // The user points at their own pages, whose key is in the address.
    for page in ["all", "design"] {
        let opened = owner.call("boards.open", json!({"page":page})).await;
        let url = opened.unwrap()["url"].as_str().unwrap().to_owned();
        let key = url.split('/').nth(3).unwrap();
        owner
            .call("browser.navigate", json!({"sessionId":"_you","url":url}))
            .await
            .unwrap();
        let from = std::time::Instant::now();
        let picked = loop {
            let pick = json!({"sessionId":"_you","x":60,"y":60,"picture":true});
            match owner.call("browser.pick", pick).await {
                Ok(picked) => break picked,
                // Not drawn yet.
                Err(error) => assert!(from.elapsed().as_secs() < 10, "{error}"),
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert!(!picked.to_string().contains(key), "{picked}");
        assert!(picked.get("board").is_none());
        assert!(picked["url"].as_str().unwrap().ends_with("/hidden"));
    }

    let html = format!(
        r#"<p id="out">start</p><script>
const say = t => {{ out.textContent += ' ' + t; }};
say('script');
fetch({gallery:?}).then(() => say('LEAK'), () => say('fetch-held'));
fetch('https://example.com').then(() => say('LEAK'), () => say('net-held'));
try {{ localStorage.x = 1; say('LEAK'); }} catch {{ say('storage-held'); }}
</script>"#
    );
    let made = world
        .tool(
            "publish_board",
            json!({"kind":"prototype","title":"Try","html":html}),
        )
        .await
        .unwrap();
    world
        .tool("browser_open", json!({"url":line(&made, "url")}))
        .await
        .unwrap();
    let out = look(
        "new Promise(r => setTimeout(() => r(document.querySelector('#out').textContent), 500))",
    )
    .await
    .unwrap();
    for part in ["script", "fetch-held", "net-held", "storage-held"] {
        assert!(out.contains(part), "{out}");
    }
    assert!(!out.contains("LEAK"), "{out}");
    world.stop().await;
}
