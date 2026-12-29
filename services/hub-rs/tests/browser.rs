//! The built-in browser against a real Chromium and a small web server.
//!
//! Skips, and says so, where there is no Chromium; `WORKSPACER_REQUIRE_CHROMIUM=1`
//! makes that a failure. `WORKSPACER_TEST_CHROMIUM` names the program to use.
#![cfg(target_os = "linux")]
use axum::{
    extract::{Query, Request},
    http::{HeaderMap, StatusCode, header},
    response::{Html, Redirect},
    routing::get,
};
use base64::Engine;
use claudemon::daemon::{ServeConfig, embedded::Options as EngineOptions};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::broadcast::Receiver;
use workspacer_hub::{
    Hub, Options,
    auth::{self, Scope},
    backend::Backend,
    client::Client,
    protocol::Event,
};

const FORM: &str = r#"<!doctype html><title>Form</title>
<h1>Profile</h1>
<label>Name <input id=name value=old></label>
<input type=password aria-label=Password id=pass>
<label><input type=checkbox id=news> Newsletter</label>
<label>Born <input type=date id=born></label>
<select aria-label=Colour id=colour><option value=r>Red</option><option value=b>Blue</option></select>
<button id=save>Save</button><button disabled>Frozen</button>
<button id=under style="position:absolute;left:500px;top:300px;width:100px;height:30px">Under</button>
<div id=cover style="position:absolute;left:480px;top:280px;width:200px;height:80px;background:#ccc">Cookie banner</div>
<button onclick="window.open('/plain?t=Popup')">Open window</button>
<button onclick="alert('Careful!'); document.title='after alert'">Warn</button>
<a href="/plain?t=Next">Next page</a>
<a href="/plain?t=Linked" target=_blank>New tab</a>
<a href="/to?u=http%3A%2F%2Ftwo.test%3APORT%2Fplain%3Ft%3DTwo" id=away>Away</a>
<p id=out></p><p id=keys></p>
<iframe title=inner srcdoc="<button onclick=&quot;parent.document.title='from inside'&quot;>Inside</button>"></iframe>
<div style="height:3000px"></div><button id=low onclick="document.title='low clicked'">Far down</button>
<script>
console.log('hello', 42);
document.querySelector('#save').onclick = async () => {
  const answer = await fetch('/api?name=' + document.querySelector('#name').value);
  document.querySelector('#out').textContent = 'Saved ' + await answer.text();
  console.error('saved');
};
addEventListener('keydown', e => document.querySelector('#keys').textContent += e.key + ' ');
document.querySelector('#name').form;
document.querySelector('#name').addEventListener('keydown', e => { if (e.key === 'Enter') document.title = 'submitted ' + e.target.value; });
</script>"#;

const MOVING: &str = r#"<!doctype html><title>Moving</title><canvas id=c width=300 height=300></canvas>
<script>let n=0;const g=c.getContext('2d');(function f(){g.fillStyle=`hsl(${n++},80%,50%)`;g.fillRect(0,0,300,300);requestAnimationFrame(f)})()</script>"#;

const FIELD: &str = r#"<!doctype html><title>Field</title>
<input id=f value=old style="position:fixed;left:0;top:0;width:300px;height:100px">
<script>f.onkeydown = e => { if (e.key === 'Enter') document.title = 'submitted ' + f.value; }</script>"#;

/// Has a frame of another Site (`127.0.0.1` in `localhost`), which Chromium
/// runs in a process of its own.
const OUTSIDE: &str = r#"<!doctype html><title>Outside</title><p id=said></p>
<script>onmessage = e => { said.textContent += e.data + ' '; }</script>
<iframe src="http://127.0.0.1:PORT/locked"></iframe>
<iframe src="http://127.0.0.1:PORT/within?HUB"></iframe>
<iframe src="http://169.254.169.254/latest"></iframe>"#;
const WITHIN: &str = r#"<!doctype html><button>Within</button><script>
const hub = location.search.slice(1);
const say = text => parent.postMessage(text, '*');
fetch(`http://127.0.0.1:${hub}/`, {mode: 'no-cors'}).then(() => say('reached'), () => say('fetch-blocked'));
const s = new WebSocket(`ws://localhost:${hub}/bus`);
s.onopen = () => say('reached'); s.onerror = () => say('socket-blocked');
</script>"#;

/// Something to point at in every corner, and a page that repeats a password.
const PICKS: &str = r#"<!doctype html><title>Picks</title><style>
body { margin: 0 } body > * { position: absolute; margin: 0; box-sizing: border-box }
#save { left: 0; top: 0; width: 100px; height: 40px }
.row { left: 0; top: 100px; width: 300px; height: 40px }
.row span { display: inline-block; width: 100px; height: 40px }
form { left: 0; top: 200px; width: 400px; height: 100px }
form input { width: 150px; height: 30px }
#said { left: 0; top: 320px; width: 400px; height: 30px }
iframe { left: 500px; top: 0; width: 200px; height: 100px; border: 0 }
x-box { left: 500px; top: 200px; width: 100px; height: 40px }
#list { left: 0; top: 400px; width: 200px; list-style: none; padding: 0 } #list li, #list i { display: block; height: 20px }
#odd { left: 250px; top: 400px; width: 200px; height: 60px; padding: 0; overflow: hidden } #odd input { width: 40px }
#dotted { left: 250px; top: 480px; width: 150px; height: 30px }
#login { left: 500px; top: 300px; width: 200px; height: 40px }
x-shut { left: 500px; top: 400px; width: 150px; height: 40px }
#size, #quiet { left: 250px; top: 540px; width: 150px; height: 44px } #quiet { visibility: hidden }
#far { left: 0; top: 500px; width: 240px; height: 30px } x-echo { left: 0; top: 550px; width: 240px; height: 30px }
#tall { left: 700px; top: 500px; width: 50px; height: 3000px; background: teal }
</style>
<ul id=list><li data-testid=row><i>1</i><li data-testid=row><i>2</i><li data-testid=row><i>3</i></ul>
<form id=odd><input name=id><input name=attributes><input name=parentElement><input name=getRootNode></form>
<input id=dotted style="-webkit-text-security:disc">
<iframe id=login srcdoc="<style>body{margin:0}input{width:180px;height:30px}</style><input type=password oninput='parent.repeat(this)'>"></iframe>
<x-shut></x-shut><select id=size size=2><option>Small<option>Large</select>
<iframe id=quiet src="http://127.0.0.1:1/"></iframe><p id=far></p><x-echo></x-echo>
<button id=save data-x="a
b" onclick="boom()"><svg width=20 height=20><path d="M0 0h20v20H0z"/></svg> Save &lt;now&gt; ```</button>
<p class="row first"><span>one</span><span>two</span></p>
<form><input type=password name=a value=attr-secret><input id=plain name=nick value=ann>
<input type=hidden name=csrf value=form-token></form>
<p id=said></p>
<iframe srcdoc="<style>body{margin:0}button{width:100px;height:50px}</style><button class=deep>In</button>"></iframe>
<x-box></x-box>
<div id=tall></div>
<script>
customElements.define('x-box', class extends HTMLElement { connectedCallback() {
  this.attachShadow({mode: 'open'}).innerHTML = '<button part=b style="width:100px;height:40px">Shade</button>'; } });
customElements.define('x-shut', class extends HTMLElement { connectedCallback() {
  const root = this.attachShadow({mode: 'closed'});
  root.innerHTML = '<input type=password style="width:140px;height:30px">';
  root.firstChild.oninput = (e) => { e.target.setAttribute('value', e.target.value); e.target.type = 'text'; }; } });
customElements.define('x-echo', class extends HTMLElement { connectedCallback() { this.attachShadow({mode: 'open'}); } });
dotted.oninput = () => dotted.setAttribute('value', dotted.value);
size.onchange = () => { size.dataset.is = size.value; };
// What another frame's field holds, in this one's words and address.
window.repeat = (field) => {
  far.textContent = 'You wrote ' + field.value;
  document.querySelector('x-echo').shadowRoot.innerHTML = '<b>' + field.value + '</b>';
  history.replaceState(null, '', '/picks?q=' + field.value + '&password=other');
};
// A page that repeats a password, and shows it once it ends in "!".
const pass = document.querySelector('[type=password]'), said = document.getElementById('said');
pass.oninput = () => {
  pass.setAttribute('value', pass.value);
  said.textContent = 'You wrote ' + pass.value;
  said.setAttribute('data-typed', pass.value);
  document.title = 'Typed ' + pass.value.length;
  if (pass.value.endsWith('!')) pass.type = 'text';
};
// A page that lies to scripts of its own world.
Object.defineProperty(Element.prototype, 'localName', { get: () => 'forged' });
Element.prototype.querySelectorAll = () => { throw new Error('forged'); };
</script>"#;

type Seen = Arc<Mutex<Vec<String>>>;

/// The web server; what was asked of it, as `host path`.
async fn site() -> (u16, Seen) {
    let seen = Seen::default();
    let log = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let page = move || async move { Html(FORM.replace("PORT", &port.to_string())) };
    let app = axum::Router::new()
        .route("/", get(page))
        .route("/picks", get(|| async { Html(PICKS) }))
        .route("/field", get(|| async { Html(FIELD) }))
        .route(
            "/outside",
            get(move |request: Request| async move {
                let hub = request.uri().query().unwrap_or_default().to_owned();
                Html(
                    OUTSIDE
                        .replace("PORT", &port.to_string())
                        .replace("HUB", &hub),
                )
            }),
        )
        .route("/within", get(|| async { Html(WITHIN) }))
        .route("/moving", get(|| async { Html(MOVING) }))
        .route(
            "/plain",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                let title = q.get("t").cloned().unwrap_or_default();
                Html(format!(
                    "<!doctype html><title>{title}</title><p>This is {title}</p>"
                ))
            }),
        )
        .route(
            "/api",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                q["name"].clone()
            }),
        )
        .route(
            "/to",
            get(|Query(q): Query<HashMap<String, String>>| async move { Redirect::to(&q["u"]) }),
        )
        .route(
            "/remember",
            get(|| async { ([(header::SET_COOKIE, "who=me; Path=/")], "kept") }),
        )
        .route(
            "/who",
            get(|headers: HeaderMap| async move {
                let cookie = headers.get(header::COOKIE);
                format!(
                    "cookies: {}",
                    cookie.map_or("none", |c| c.to_str().unwrap())
                )
            }),
        )
        .route(
            "/file",
            get(|| async {
                (
                    [(
                        header::CONTENT_DISPOSITION,
                        "attachment; filename=report.csv",
                    )],
                    "a,b",
                )
            }),
        )
        .route("/empty", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/locked",
            get(|| async {
                (
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, "Basic realm=x")],
                    Html("<title>Locked</title>Sign in first"),
                )
            }),
        )
        .layer(axum::middleware::from_fn(
            move |request: Request, next: axum::middleware::Next| {
                let host = request.headers()[header::HOST].to_str().unwrap().to_owned();
                log.lock()
                    .unwrap()
                    .push(format!("{host} {}", request.uri()));
                async move { next.run(request).await }
            },
        ))
        .fallback(|| async { StatusCode::NOT_FOUND });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, seen)
}

fn chromium() -> Option<PathBuf> {
    let named = std::env::var_os("WORKSPACER_TEST_CHROMIUM").map(PathBuf::from);
    let found = named
        .into_iter()
        .chain([
            "/opt/pw-browsers/chromium".into(),
            // First of the installed ones: Ubuntu lets it run its sandbox.
            "/usr/bin/google-chrome".into(),
            "/usr/bin/chromium".into(),
            "/usr/bin/chromium-browser".into(),
        ])
        .find(|path| path.exists());
    if found.is_none() {
        let required = std::env::var("WORKSPACER_REQUIRE_CHROMIUM").is_ok_and(|v| v == "1");
        assert!(
            !required,
            "WORKSPACER_REQUIRE_CHROMIUM=1, but there is none"
        );
        eprintln!("SKIPPED: no Chromium on this machine; the browser was NOT tested");
    }
    found
}

/// A hub's options with short waits, and a mark to find its Chromium by.
fn options(dir: &std::path::Path, program: &std::path::Path) -> (Options, String) {
    let config = dir.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("config.yaml"),
        format!("browser:\n  path: {}\n", program.display()),
    )
    .unwrap();
    let mark = format!("--workspacer-test={}", uuid::Uuid::new_v4());
    let mut options = Options::default();
    options.token = "browser-owner".into();
    options.scoped_tokens = Some(dir.join("tokens.json"));
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
    options.data_dir = Some(dir.join("hub"));
    options.config_dir = Some(config);
    options.browser.switches = vec![
        mark.clone(),
        "--no-proxy-server".into(),
        "--host-resolver-rules=MAP one.test 127.0.0.1,MAP two.test 127.0.0.1".into(),
    ];
    options.browser.lease = Duration::from_secs(2);
    options.browser.ask_wait = Duration::from_millis(1500);
    options.browser.ended = Duration::from_secs(1);
    (options, mark)
}

/// This hub's Chromium: its processes, helpers included, and its profile.
fn running(mark: &str) -> (Vec<i32>, Option<PathBuf>) {
    let (mut found, mut profile) = (Vec::new(), None);
    let mut parents = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
        else {
            continue;
        };
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        let after = stat.rsplit(") ").next().unwrap_or_default();
        if let Some(parent) = after.split(' ').nth(1).and_then(|n| n.parse::<i32>().ok()) {
            parents.push((pid, parent));
        }
        let line = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let line = String::from_utf8_lossy(&line);
        // Only the main one has a switch Chromium does not know.
        if line.split('\0').any(|part| part == mark) {
            found.push(pid);
            profile = line
                .split('\0')
                .find_map(|part| part.strip_prefix("--user-data-dir="))
                .map(PathBuf::from)
                .or(profile);
        }
    }
    let mut at = 0;
    while let Some(parent) = found.get(at).copied() {
        at += 1;
        let children = parents.iter().filter(|(_, p)| *p == parent);
        found.extend(children.map(|(pid, _)| *pid));
    }
    found.sort_unstable();
    found.dedup();
    (found, profile)
}

struct World {
    hub: Hub,
    bus: String,
    tokens: PathBuf,
    mark: String,
    port: u16,
    seen: Seen,
    owner: Client,
    events: Mutex<Receiver<Event>>,
    dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Option<Self> {
        Self::with(|_| ()).await
    }
    async fn with(change: impl FnOnce(&mut Options)) -> Option<Self> {
        let program = chromium()?;
        let dir = tempfile::tempdir().unwrap();
        let (mut options, mark) = options(dir.path(), &program);
        change(&mut options);
        let tokens = options.scoped_tokens.clone().unwrap();
        let hub = Hub::start(options).unwrap();
        let address = hub.ready().await.unwrap().unwrap();
        let bus = format!("ws://{address}/bus");
        let owner = Client::connect_remote(&bus, "browser-owner").await.unwrap();
        let events = Mutex::new(owner.events());
        owner
            .topics(["browser.changed".into(), "browser.frame.*".into()].into())
            .await
            .unwrap();
        let (port, seen) = site().await;
        Some(Self {
            hub,
            bus,
            tokens,
            mark,
            port,
            seen,
            owner,
            events,
            dir,
        })
    }

    async fn agent(&self, id: &str) -> Agent {
        let label = format!("session:{id}");
        let record = auth::mint(&self.tokens, Scope::Operator, &label).unwrap();
        auth::update_records(&self.tokens, |records| {
            let row = records.last_mut().unwrap();
            row.metadata.insert("plugins".into(), json!(["*"]));
            row.metadata.insert("role".into(), json!("manager"));
            Ok(())
        })
        .unwrap();
        Agent {
            client: Client::connect_remote(&self.bus, &record.token)
                .await
                .unwrap(),
            base: format!("http://localhost:{}", self.port),
        }
    }

    async fn own(&self, method: &str, params: Value) -> Result<Value, String> {
        call(&self.owner, method, params).await
    }
    async fn state(&self, id: &str) -> Value {
        let list = self.own("list", json!({})).await.unwrap();
        let browsers = list["browsers"].as_array().unwrap();
        let found = browsers.iter().find(|row| row["sessionId"] == id);
        found.cloned().unwrap_or_default()
    }
    /// The state of `id` once `ready` says so.
    async fn when(&self, id: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let from = Instant::now();
        loop {
            let state = self.state(id).await;
            if ready(&state) {
                return state;
            }
            assert!(from.elapsed() < Duration::from_secs(10), "still {state}");
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    /// The next frame of `id`, and how long it took.
    async fn frame(&self, id: &str, limit: Duration) -> Option<Value> {
        let topic = format!("browser.frame.{id}");
        let mut events = self.owner.events();
        std::mem::swap(&mut events, &mut self.events.lock().unwrap());
        let found = tokio::time::timeout(limit, async {
            loop {
                if let Ok(event) = events.recv().await
                    && event.topic == topic
                {
                    return event.data.unwrap();
                }
            }
        })
        .await
        .ok();
        *self.events.lock().unwrap() = events;
        found
    }
    fn forget_events(&self) {
        *self.events.lock().unwrap() = self.owner.events();
    }
    fn asked_for(&self, host: &str) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|line| line.starts_with(host)).count()
    }
}

struct Agent {
    client: Client,
    base: String,
}
impl Agent {
    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        call(&self.client, method, params).await
    }
    async fn open(&self, path: &str) -> Result<Value, String> {
        let url = if path.starts_with('/') {
            format!("{}{path}", self.base)
        } else {
            path.to_owned()
        };
        self.call("open", json!({"url": url})).await
    }
    async fn tree(&self) -> String {
        let answer = self.call("snapshot", json!({})).await.unwrap();
        answer["tree"].as_str().unwrap().to_owned()
    }
    /// The ref of the first line of a snapshot with all of `words`.
    async fn find(&self, words: &str) -> String {
        let tree = self.tree().await;
        let line = tree
            .lines()
            .find(|line| words.split(' ').all(|word| line.contains(word)))
            .unwrap_or_else(|| panic!("no {words:?} in\n{tree}"));
        let from = line.find("[ref=").unwrap() + 5;
        line[from..].split(']').next().unwrap().to_owned()
    }
    async fn act(&self, action: &str, words: &str, mut rest: Value) -> Result<Value, String> {
        rest["action"] = json!(action);
        if !words.is_empty() {
            rest["ref"] = json!(self.find(words).await);
        }
        self.call("act", rest).await
    }
    async fn js(&self, expression: &str) -> Value {
        let answer = self
            .call("evaluate", json!({"expression": expression}))
            .await;
        answer.unwrap()["value"].clone()
    }
}

async fn call(client: &Client, method: &str, params: Value) -> Result<Value, String> {
    client
        .call_with_timeout(
            &format!("browser.{method}"),
            params,
            Duration::from_secs(60),
        )
        .await
        .map_err(|error| error.to_string())
}

/// The size a JPEG or PNG says it has.
fn picture(data: &Value) -> (u32, u32) {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_str().unwrap())
        .unwrap();
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let side = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        assert!(bytes.ends_with(b"IEND\xaeB`\x82"));
        return (side(16), side(20));
    }
    assert!(bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]));
    let mut at = 2;
    loop {
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if matches!(bytes[at + 1], 0xc0..=0xc2) {
            let side = |at: usize| u32::from(u16::from_be_bytes([bytes[at], bytes[at + 1]]));
            return (side(at + 7), side(at + 5));
        }
        at += 2 + length;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_opens_reads_and_works_a_page() {
    let Some(world) = World::new().await else {
        return;
    };
    let agent = world.agent("worker").await;
    let error = agent.call("snapshot", json!({})).await.unwrap_err();
    assert!(error.contains("No page is open"), "{error}");

    let from = Instant::now();
    let page = agent.open("/").await.unwrap();
    eprintln!("first open, Chromium included: {:?}", from.elapsed());
    assert_eq!(page["title"], "Form");
    assert_eq!(page["loading"], false);
    assert_eq!(page["tabs"].as_array().unwrap().len(), 1);

    let tree = agent.tree().await;
    eprintln!("{tree}");
    for part in ["Profile", "Name", "old", "Save", "Inside", "Newsletter"] {
        assert!(tree.contains(part), "no {part} in\n{tree}");
    }

    // Type over what is there, click, and the answer the click fetched is in.
    agent
        .act(
            "type",
            "textbox Name",
            json!({"text": "Ada", "clear": true}),
        )
        .await
        .unwrap();
    let from = Instant::now();
    agent.act("click", "button Save", json!({})).await.unwrap();
    let took = from.elapsed();
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(agent.tree().await.contains("Saved Ada"));
    // One that causes nothing does not wait for anything.
    let from = Instant::now();
    agent
        .act("click", "checkbox Newsletter", json!({}))
        .await
        .unwrap();
    eprintln!("snapshot and a quiet click: {:?}", from.elapsed());
    assert!(from.elapsed() < Duration::from_millis(1500));
    assert_eq!(agent.js("news.checked").await, true);

    let entered = agent
        .act(
            "type",
            "textbox Name",
            json!({"text": " L", "submit": true}),
        )
        .await
        .unwrap();
    assert_eq!(entered["title"], "submitted Ada L");
    agent
        .act("type", "date Born", json!({"text": "1815-12-10"}))
        .await
        .unwrap();
    assert_eq!(agent.js("born.value").await, "1815-12-10");
    agent
        .act("select", "combobox Colour", json!({"value": "Blue"}))
        .await
        .unwrap();
    assert_eq!(agent.js("colour.value").await, "b");
    let error = agent
        .act("select", "combobox Colour", json!({"value": "Green"}))
        .await
        .unwrap_err();
    assert!(error.contains("Red, Blue"), "{error}");
    agent
        .call("act", json!({"action": "press", "key": "Control+k"}))
        .await
        .unwrap();
    let keys = agent.js("keys.textContent").await;
    assert!(
        keys.as_str().unwrap().ends_with("Control k ") || keys.as_str().unwrap().ends_with("k ")
    );

    // A password is in no step, snapshot or error.
    agent
        .act("type", "textbox Password", json!({"text": "hunter2"}))
        .await
        .unwrap();
    // Text typed in a field sends for no spelling dictionary.
    let profile = running(&world.mark).1.unwrap();
    assert!(profile.join("Default").exists());
    assert!(!profile.join("Dictionaries").exists());
    assert_eq!(agent.js("pass.value").await, "hunter2");
    assert!(!agent.tree().await.contains("hunter2"));
    assert!(!world.state("worker").await.to_string().contains("hunter2"));

    let error = agent
        .act("click", "button Under", json!({}))
        .await
        .unwrap_err();
    assert!(error.contains("Cookie banner"), "{error}");
    let error = agent
        .act("click", "button Frozen", json!({}))
        .await
        .unwrap_err();
    assert!(error.contains("disabled"), "{error}");
    let inside = agent.act("click", "button Inside", json!({})).await;
    assert_eq!(inside.unwrap()["title"], "from inside");
    let low = agent.act("click", "Far", json!({})).await.unwrap();
    assert_eq!(low["title"], "low clicked");
    let state = world.state("worker").await;
    assert_eq!(state["driver"], "agent");
    assert_eq!(state["step"]["label"], "Click \"Far down\"");
    let y = state["step"]["y"].as_f64().unwrap();
    assert!((0.0..800.0).contains(&y), "{state}");
    agent
        .call("act", json!({"action": "scroll", "y": -10_000}))
        .await
        .unwrap();
    assert_eq!(agent.js("scrollY").await, 0);

    // The page stops at its dialog; the agent does not.
    let warned = agent.act("click", "Warn", json!({})).await.unwrap();
    assert!(warned["note"].as_str().unwrap().contains("Careful!"));
    assert_eq!(warned["title"], "after alert");

    // A question is a no unless the agent says otherwise, for that action.
    agent
        .js("onmouseup = () => { document.title = String([confirm('Delete?'), prompt('Why?')]) }; 0")
        .await;
    let no = agent.act("click", "button Save", json!({})).await.unwrap();
    assert_eq!(no["title"], "false,", "{no}");
    assert!(no["note"].as_str().unwrap().contains("`dialog`: accept"));
    let yes = json!({"dialog": "accept", "value": "old"});
    let yes = agent.act("click", "button Save", yes).await.unwrap();
    assert_eq!(yes["title"], "true,old", "{yes}");
    let no = agent.act("click", "button Save", json!({})).await.unwrap();
    assert_eq!(no["title"], "false,", "{no}");
    agent.js("onmouseup = null; 0").await;

    // A request the action's page made and was refused is told of.
    agent
        .js("onmouseup = () => { fetch('/nowhere', {method: 'PUT'}) }; 0")
        .await;
    let failed = agent.act("click", "button Save", json!({})).await.unwrap();
    let note = failed["note"].as_str().unwrap();
    assert!(
        note.contains("PUT") && note.contains("/nowhere (404)"),
        "{note}"
    );
    agent.js("onmouseup = null; 0").await;
    let fine = agent.act("click", "button Save", json!({})).await.unwrap();
    assert!(fine["note"].is_null(), "{fine}");

    // An element drawn anew is the same one to an agent, if its name is its
    // own.
    let anew = "document.body.insertAdjacentHTML('beforeend', '<p id=board></p>'); \
        draw = (...names) => { board.innerHTML = names.map((name) => \
        `<button onclick=\"document.title='took ' + this.textContent\">${name}</button>`).join(''); }; \
        draw('Oak', 'Elm', 'Fir', 'Fir'); 0";
    agent.js(anew).await;
    let tree = agent.call("snapshot", json!({})).await.unwrap();
    let tree = tree["tree"].as_str().unwrap().to_owned();
    let click = |name: &str| {
        let line = tree.lines().find(|line| line.contains(name)).unwrap();
        let named = line.split("ref=").nth(1).unwrap().split(']').next();
        json!({"action": "click", "ref": named.unwrap()})
    };
    agent.js("draw('Elm', 'Fir', 'Oak'); 0").await;
    let took = agent.call("act", click("button \"Oak\"")).await.unwrap();
    assert_eq!(took["title"], "took Oak");
    for (name, page) in [("Fir", "draw('Fir'); 0"), ("Elm", "draw('Elm', 'Elm'); 0")] {
        agent.js(page).await;
        let click = click(&format!("button \"{name}\""));
        let error = agent.call("act", click).await.unwrap_err();
        assert!(error.contains("not on the page any more"), "{error}");
    }

    // What a script gives, throws, and may not give.
    assert_eq!(agent.js("({a: [1, null]})").await, json!({"a": [1, null]}));
    assert_eq!(agent.js("undefined").await, Value::Null);
    assert_eq!(agent.js("Promise.resolve(7)").await, 7);
    let thrown = json!({"expression": "nothing.here"});
    let error = agent.call("evaluate", thrown).await.unwrap_err();
    assert!(error.contains("ReferenceError"), "{error}");
    let long = json!({"expression": "'x'.repeat(100000)"});
    let error = agent.call("evaluate", long).await.unwrap_err();
    assert!(error.contains("64 KB"), "{error}");

    let logs = agent
        .call("logs", json!({"kind": "console", "clear": true}))
        .await
        .unwrap();
    let entries = logs["entries"].as_array().unwrap();
    assert_eq!(entries[0]["text"], "hello 42");
    assert!(
        entries
            .iter()
            .any(|e| e["level"] == "error" && e["text"] == "saved")
    );
    let again = agent.call("logs", json!({"kind": "console"})).await;
    assert_eq!(again.unwrap(), json!({"entries": [], "dropped": 0}));
    let network = agent.call("logs", json!({"kind": "network"})).await;
    let network = network.unwrap();
    let saved = network["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["url"].as_str().unwrap().contains("/api?name=Ada"))
        .unwrap()
        .clone();
    assert_eq!(
        (&saved["status"], &saved["type"]),
        (&json!(200), &json!("fetch"))
    );

    // Pictures are in CSS pixels, whole pages and single elements too.
    let shot = agent.call("screenshot", json!({})).await.unwrap();
    assert_eq!(shot["mimeType"], "image/png");
    assert_eq!(picture(&shot["data"]), (1280, 800));
    assert_eq!(
        (&shot["width"], &shot["height"]),
        (&json!(1280), &json!(800))
    );
    let whole = agent.call("screenshot", json!({"fullPage": true})).await;
    let (_, height) = picture(&whole.unwrap()["data"]);
    assert!(height > 3000, "{height}");
    let button = agent.find("button Save").await;
    let one = agent.call("screenshot", json!({"ref": button})).await;
    let (width, height) = picture(&one.unwrap()["data"]);
    assert!(width < 100 && height < 50, "{width}x{height}");

    agent
        .call(
            "act",
            json!({"action": "resize", "width": 500, "height": 400}),
        )
        .await
        .unwrap();
    assert_eq!(
        agent.js("[innerWidth, innerHeight]").await,
        json!([500, 400])
    );
    let waiting = json!({"action": "wait", "text": "later on", "ms": 3000});
    agent
        .js("setTimeout(() => out.textContent = 'Later  on', 400), 0")
        .await;
    agent.call("act", waiting).await.unwrap();
    let never = json!({"action": "wait", "text": "never", "ms": 200});
    let error = agent.call("act", never).await.unwrap_err();
    assert!(error.contains("did not appear"), "{error}");

    // Another page: the old refs are refused rather than used on it.
    let old = agent.find("button Save").await;
    let next = agent.act("click", "link Next", json!({})).await.unwrap();
    assert_eq!(next["title"], "Next");
    let stale = json!({"action": "click", "ref": old});
    let error = agent.call("act", stale).await.unwrap_err();
    assert!(error.contains("new snapshot"), "{error}");
    let back = agent.call("open", json!({"go": "back"})).await.unwrap();
    assert_eq!(back["title"], "Form");
    world
        .when("worker", |s| {
            s["canGoBack"] == false && s["canGoForward"] == true
        })
        .await;
    let error = agent.call("open", json!({"go": "back"})).await.unwrap_err();
    assert!(error.contains("no page to go back"), "{error}");
    agent.call("open", json!({"go": "reload"})).await.unwrap();
    // Within one document, too.
    agent.js("history.pushState(0, '', '/#two'); 0").await;
    let back = agent.call("open", json!({"go": "back"})).await.unwrap();
    assert!(!back["url"].as_str().unwrap().contains("#two"), "{back}");

    // Pages that are none.
    let file = agent.open("/file").await.unwrap();
    assert!(
        file["note"].as_str().unwrap().contains("report.csv"),
        "{file}"
    );
    assert_eq!(file["loading"], false);
    let empty = agent.open("/empty").await.unwrap();
    assert_eq!(
        (&empty["title"], &empty["loading"]),
        (&json!("Form"), &json!(false))
    );
    assert_eq!(agent.open("/locked").await.unwrap()["title"], "Locked");
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = free.local_addr().unwrap().port();
    drop(free);
    let error = agent
        .open(&format!("http://localhost:{nobody}/"))
        .await
        .unwrap_err();
    assert!(error.contains("Is its server running"), "{error}");

    assert_eq!(
        agent.call("close", json!({})).await.unwrap(),
        json!({"ok": true})
    );
    assert_eq!(world.state("worker").await, Value::Null);
    world.hub.shutdown().unwrap();
}

/// A phone answers for an agent's browser while the owner lets it, once at a
/// time, and holds nothing else of `browser.*`.
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_phone_answers_for_a_site_only_while_the_owner_lets_it() {
    let Some(world) = World::new().await else {
        return;
    };
    let agent = world.agent("worker").await;
    let url = |name: &str| format!("http://{name}.test:{}/plain?t=Page", world.port);
    let paired = |scope: Scope| auth::mint_session(&world.tokens, scope, "").unwrap();
    let grant = |id: &str, enabled: bool| json!({"id": id, "enabled": enabled});
    let set = "remote.setSiteApprovals";
    let (secret, phone) = paired(Scope::Operator);
    let connect = async |secret: &str| Client::connect_remote(&world.bus, secret).await.unwrap();
    let client = connect(&secret).await;

    agent.open(&url("one")).await.unwrap_err();
    let ask = world.state("worker").await["asks"][0]["id"].clone();
    let answer = |allow: bool, remember: bool, id: &Value| json!({"sessionId": "worker", "id": id, "allow": allow, "remember": remember});
    let decide = "browser.decideSite";

    // Off for a new device, and on for no other kind, whatever is stored.
    assert_eq!(
        client.call("remote.pairingInfo", json!({})).await.unwrap()["decidesSites"],
        false
    );
    assert!(
        client
            .call(decide, answer(true, false, &ask))
            .await
            .is_err()
    );
    // The right to approve ticket changes is another one.
    world
        .owner
        .call("remote.setTicketApprovals", grant(&phone.id(), true))
        .await
        .unwrap();
    assert!(
        client
            .call(decide, answer(true, false, &ask))
            .await
            .is_err()
    );
    for scope in [Scope::Triage, Scope::View] {
        let (secret, device) = paired(scope);
        assert!(
            world
                .owner
                .call(set, grant(&device.id(), true))
                .await
                .is_err()
        );
        auth::update_records(&world.tokens, |records| {
            let row = records.iter_mut().find(|r| r.id() == device.id()).unwrap();
            row.metadata.insert("decidesSites".into(), json!(true));
            Ok(())
        })
        .unwrap();
        let other = connect(&secret).await;
        assert_eq!(
            other.call("remote.pairingInfo", json!({})).await.unwrap()["decidesSites"],
            false
        );
        assert!(other.call(decide, answer(true, false, &ask)).await.is_err());
    }
    assert!(client.call(set, grant(&phone.id(), true)).await.is_err());
    assert_eq!(world.asked_for("one.test"), 0);

    // On: the open connection may, at once.
    let on = world
        .owner
        .call(set, grant(&phone.id(), true))
        .await
        .unwrap();
    assert_eq!(on["enabled"], true);
    let rows = world
        .owner
        .call("remote.tokensList", json!({}))
        .await
        .unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == phone.id())
        .unwrap();
    assert_eq!(
        (&row["decidesSites"], &row["mayDecideSites"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(
        client.call("remote.pairingInfo", json!({})).await.unwrap()["decidesSites"],
        true
    );
    // Not for good, not for the user's own browser, and nothing else.
    let error = client
        .call(decide, answer(true, true, &ask))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("once"), "{error}");
    let own = json!({"sessionId": "_you", "id": ask, "allow": true});
    let error = client.call(decide, own).await.unwrap_err();
    assert!(error.to_string().contains("once"), "{error}");
    for (method, params) in [
        ("list", json!({})),
        ("watch", json!({"sessionId": "worker"})),
        (
            "navigate",
            json!({"sessionId": "worker", "url": url("one")}),
        ),
        ("input", json!({"sessionId": "worker", "events": []})),
        ("forgetSite", json!({"site": "x"})),
        ("recordings", json!({})),
        ("end", json!({"sessionId": "worker"})),
    ] {
        let error = client
            .call(&format!("browser.{method}"), params)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("owner-only"),
            "{method}: {error}"
        );
    }
    assert_eq!(world.asked_for("one.test"), 0);
    client
        .call(decide, answer(true, false, &ask))
        .await
        .unwrap();
    world
        .when("worker", |s| s["tabs"][0]["title"] == "Page")
        .await;
    // Answered: another tap does nothing to what is asked next.
    let error = client
        .call(decide, answer(true, false, &ask))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer open"), "{error}");

    // No is no, for this browser alone; and off again is off at once.
    agent.open(&url("two")).await.unwrap_err();
    let ask = world.state("worker").await["asks"][0]["id"].clone();
    client
        .call(decide, answer(false, false, &ask))
        .await
        .unwrap();
    let error = agent.open(&url("two")).await.unwrap_err();
    assert!(!error.contains("not answered"), "{error}");
    assert_eq!(world.asked_for("two.test"), 0);
    let other = world.agent("other").await;
    other.open(&url("two")).await.unwrap_err();
    let ask = world.state("other").await["asks"][0]["id"].clone();
    world
        .owner
        .call(set, grant(&phone.id(), false))
        .await
        .unwrap();
    let late = json!({"sessionId": "other", "id": ask, "allow": true});
    assert!(client.call(decide, late).await.is_err());
    assert_eq!(world.asked_for("two.test"), 0);
    world.hub.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_site_waits_for_the_user_and_the_hub_itself_is_never_reached() {
    let Some(world) = World::new().await else {
        return;
    };
    let agent = world.agent("worker").await;
    let port = world.port;
    let one = format!("http://one.test:{port}/plain?t=One");
    let two = format!("http://two.test:{port}/plain?t=Two");

    // Nobody answers in time: the call ends, the question stays, and nothing
    // was asked of the Site.
    let error = agent.open(&one).await.unwrap_err();
    assert!(
        error.contains("not answered") && error.contains("one.test"),
        "{error}"
    );
    assert_eq!(world.asked_for("one.test"), 0);
    let state = world.state("worker").await;
    let ask = state["asks"][0].clone();
    assert_eq!(ask["site"], format!("http://one.test:{port}"));
    // Nor can an agent answer it, or list what the user sees.
    let decide = |allow: bool, remember: bool, id: &Value| json!({"sessionId": "worker", "id": id, "allow": allow, "remember": remember});
    let answer = decide(true, false, &ask["id"]);
    assert!(agent.call("decideSite", answer.clone()).await.is_err());
    for method in ["list", "watch", "navigate", "input", "end"] {
        let params = json!({"sessionId": "worker", "events": [], "url": one});
        let error = agent.call(method, params).await.unwrap_err();
        assert!(!error.contains("not valid"), "{method}: {error}");
    }
    assert_eq!(world.asked_for("one.test"), 0);
    // Yes: the page that was held loads.
    world.own("decideSite", answer).await.unwrap();
    let state = world
        .when("worker", |s| s["tabs"][0]["title"] == "One")
        .await;
    assert_eq!(state["asks"], json!([]));
    assert_eq!(agent.open(&one).await.unwrap()["title"], "One");

    // A redirect from an open page to another Site: no, and it stays no.
    let redirect = format!("/to?u=http%3A%2F%2Ftwo.test%3A{port}%2Fplain%3Ft%3DTwo");
    let refuse = async {
        let state = world.when("worker", |s| s["asks"][0].is_object()).await;
        let no = decide(false, false, &state["asks"][0]["id"]);
        world.own("decideSite", no).await.unwrap();
    };
    let (opened, ()) = tokio::join!(agent.open(&redirect), refuse);
    let error = opened.unwrap_err();
    assert!(error.contains("two.test"), "{error}");
    let error = agent.open(&two).await.unwrap_err();
    assert!(
        error.contains("two.test") && !error.contains("not answered"),
        "{error}"
    );
    // By a link, a script, a window and a tab of its own.
    agent.open("/").await.unwrap();
    let away = agent.act("click", "link Away", json!({})).await.unwrap();
    assert!(
        away["note"].as_str().unwrap().contains("two.test"),
        "{away}"
    );
    agent.open("/").await.unwrap();
    for script in [
        format!("location.href = '{two}'; 0"),
        format!("window.open('{two}'); 0"),
        format!("open('about:blank').location = '{two}'; 0"),
        format!(
            "const a = document.createElement('a'); a.href = '{two}'; a.target = '_blank'; a.click(); 0"
        ),
        format!("open('data:text/html,<script>location=\"{two}\"</script>'); 0"),
    ] {
        let _ = agent.call("evaluate", json!({"expression": script})).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        agent.call("close", json!({})).await.unwrap();
        // The user's no was for that Browser.
        agent.open("/").await.unwrap();
    }
    assert_eq!(world.asked_for("two.test"), 0);

    // Remembered, in the file and for the next Browser.
    let allow = async {
        let state = world.when("worker", |s| s["asks"][0].is_object()).await;
        let yes = decide(true, true, &state["asks"][0]["id"]);
        world.own("decideSite", yes).await.unwrap();
    };
    let (opened, ()) = tokio::join!(agent.open(&redirect), allow);
    assert_eq!(opened.unwrap()["title"], "Two");
    let other = world.agent("other").await;
    assert_eq!(other.open(&two).await.unwrap()["title"], "Two");
    let site = format!("http://two.test:{port}");
    let stored = std::fs::read_to_string(world.dir.path().join("config/browser-sites.json"));
    assert!(stored.unwrap().contains(&site));
    let list = world.own("list", json!({})).await.unwrap();
    assert_eq!(list["sites"], json!([{"site": site, "allowed": true}]));
    world
        .own("forgetSite", json!({"site": site}))
        .await
        .unwrap();
    let error = other.open(&two).await.unwrap_err();
    assert!(error.contains("not answered"), "{error}");
    // What the user types is their answer.
    let typed = json!({"sessionId": "other", "url": two});
    world.own("navigate", typed).await.unwrap();
    world
        .when("other", |s| {
            s["tabs"][0]["title"] == "Two" && s["asks"] == json!([])
        })
        .await;

    // All sites at once: the user's to say, never an agent's.
    let third = world.agent("third").await;
    let all = json!({"browser": {"allowAllSites": true}});
    let _ = third.client.call("config.save", all.clone()).await;
    let error = third.open(&two).await.unwrap_err();
    assert!(error.contains("not answered"), "{error}");
    let owner = Client::connect_remote(&world.bus, "browser-owner")
        .await
        .unwrap();
    // A no for good stays one.
    let refused = world.agent("refused").await;
    let state = world.when("third", |s| s["asks"][0].is_object()).await;
    let one_site = format!("http://one.test:{port}");
    let _ = refused
        .open(&format!("{one_site}/plain"))
        .await
        .unwrap_err();
    let ask = world.state("refused").await["asks"][0]["id"].clone();
    let no = json!({"sessionId": "refused", "id": ask, "allow": false, "remember": true});
    world.own("decideSite", no).await.unwrap();
    owner.call("config.save", all).await.unwrap();
    assert_eq!(state["asks"].as_array().unwrap().len(), 1);
    world
        .when("third", |s| {
            s["tabs"][0]["title"] == "Two" && s["asks"] == json!([])
        })
        .await;
    let fourth = world.agent("fourth").await;
    assert_eq!(fourth.open(&two).await.unwrap()["title"], "Two");
    let error = fourth.open(&format!("{one_site}/plain")).await.unwrap_err();
    assert!(error.contains("does not allow"), "{error}");
    let list = world.own("list", json!({})).await.unwrap();
    assert_eq!(list["sites"], json!([{"site": one_site, "allowed": false}]));
    // What is never loaded still is not, from here on with that setting.

    // This hub's bus, for a page and for any script, and for the user too.
    let bus = world.bus.replace("ws://", "").replace("/bus", "");
    let hub_port = bus.rsplit(':').next().unwrap().to_owned();
    for host in [
        "127.0.0.1",
        "localhost",
        "[::1]",
        "2130706433",
        "127.1",
        "localhost.",
        "one.test",
    ] {
        let url = format!("http://{host}:{hub_port}/");
        let error = agent.open(&url).await.unwrap_err();
        assert!(error.contains("Workspacer"), "{url}: {error}");
        let typed = json!({"sessionId": "_you", "url": url});
        assert!(world.own("navigate", typed).await.is_err());
    }
    agent.open("/").await.unwrap();
    for host in ["127.0.0.1", "localhost", "[::1]"] {
        let script = format!(
            "fetch('http://{host}:{hub_port}/', {{mode: 'no-cors'}}).then(() => 'reached', () => 'blocked')"
        );
        assert_eq!(agent.js(&script).await, "blocked", "{host}");
        let script = format!(
            "new Promise(done => {{ const s = new WebSocket('ws://{host}:{hub_port}/bus'); s.onopen = () => done('reached'); s.onerror = () => done('blocked'); }})"
        );
        assert_eq!(agent.js(&script).await, "blocked", "{host}");
    }
    let error = agent
        .open("http://169.254.169.254/latest/meta-data")
        .await
        .unwrap_err();
    assert!(!error.contains("not answered"), "{error}");
    for url in [
        "file:///etc/passwd",
        "chrome://version",
        "javascript:alert(1)",
        "view-source:http://localhost/",
    ] {
        let error = agent.open(url).await.unwrap_err();
        assert!(!error.contains("not answered"), "{url}: {error}");
    }
    world.hub.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_user_watches_and_drives() {
    let Some(world) = World::new().await else {
        return;
    };
    let error = world
        .own(
            "navigate",
            json!({"sessionId": "nobody", "url": "localhost"}),
        )
        .await
        .unwrap_err();
    assert!(error.contains("no session"), "{error}");
    let base = format!("http://localhost:{}", world.port);

    // Watching comes first, as the pane does it.
    let watch = json!({"sessionId": "_you", "width": 1000, "height": 600, "scale": 1.0});
    let state = world.own("watch", watch.clone()).await.unwrap();
    assert_eq!(state["open"], false);
    let from = Instant::now();
    let state = world
        .own(
            "navigate",
            json!({"sessionId": "_you", "url": format!("{base}/")}),
        )
        .await
        .unwrap();
    assert_eq!(state["open"], true);
    let frame = world.frame("_you", Duration::from_secs(10)).await.unwrap();
    eprintln!("first frame, Chromium included: {:?}", from.elapsed());
    assert_eq!(
        (&frame["width"], &frame["height"]),
        (&json!(1000), &json!(600))
    );
    assert_eq!(picture(&frame["data"]), (1000, 600));
    let state = world
        .when("_you", |s| {
            s["tabs"][0]["title"] == "Form" && s["tabs"][0]["loading"] == false
        })
        .await;
    assert_eq!(
        state["viewport"],
        json!({"width": 1000, "height": 600, "scale": 1.0})
    );

    // An idle page sends nothing, but whoever joins gets its picture.
    while world
        .frame("_you", Duration::from_millis(500))
        .await
        .is_some()
    {}
    world.own("watch", watch.clone()).await.unwrap();
    let from = Instant::now();
    world.frame("_you", Duration::from_secs(2)).await.unwrap();
    eprintln!("an idle page's frame: {:?}", from.elapsed());

    // As sharp as asked, up to 3, and in sizes larger than most screens.
    for (width, height, scale) in [
        (1000, 600, 2.0),
        (800, 500, 1.25),
        (640, 400, 3.0),
        (2560, 1440, 1.0),
    ] {
        let size = json!({"sessionId": "_you", "width": width, "height": height, "scale": scale});
        world.own("watch", size).await.unwrap();
        let wanted = (
            (f64::from(width) * scale) as u32,
            (f64::from(height) * scale) as u32,
        );
        let from = Instant::now();
        loop {
            let frame = world.frame("_you", Duration::from_secs(5)).await.unwrap();
            let got = picture(&frame["data"]);
            if got == wanted {
                assert_eq!(
                    (&frame["width"], &frame["height"]),
                    (&json!(width), &json!(height))
                );
                break;
            }
            assert!(
                from.elapsed() < Duration::from_secs(5),
                "{got:?}, not {wanted:?}"
            );
        }
        eprintln!("{width}x{height} at {scale}: {:?}", from.elapsed());
    }
    world.own("watch", watch.clone()).await.unwrap();

    // Mouse, keys, text and wheel.
    let page = |script: &str| {
        let script = script.to_owned();
        let world = &world;
        async move {
            // The page's title is the only thing the owner reads back.
            world
                .when("_you", move |s| s["tabs"][0]["title"] == script.as_str())
                .await
        }
    };
    let input = |events: Value| world.own("input", json!({"sessionId": "_you", "events": events}));
    let click = |x: f64, y: f64| {
        json!([
            {"type": "mouse", "kind": "move", "x": x, "y": y},
            {"type": "mouse", "kind": "down", "x": x, "y": y, "button": "left", "clicks": 1},
            {"type": "mouse", "kind": "up", "x": x, "y": y, "button": "left", "clicks": 1}])
    };
    input(json!([{"type": "mouse", "kind": "move", "x": 5, "y": 5}]))
        .await
        .unwrap();
    world
        .own(
            "navigate",
            json!({"sessionId": "_you", "url": format!("{base}/field")}),
        )
        .await
        .unwrap();
    page("Field").await;
    input(click(120.0, 50.0)).await.unwrap();
    assert_eq!(world.state("_you").await["driver"], "user");
    let mut events = vec![json!({"type": "key", "key": "End"})];
    for letter in ["n", "e", "s", "s"] {
        events.push(json!({"type": "key", "key": letter, "text": letter}));
    }
    events.push(json!({"type": "text", "text": " and paste"}));
    events.push(json!({"type": "key", "key": "Enter", "text": "\r"}));
    input(json!(events)).await.unwrap();
    page("submitted oldness and paste").await;
    let error = input(json!([{"type": "key", "key": "secret", "modifiers": "x"}]))
        .await
        .unwrap_err();
    assert!(
        error.contains("not valid") && !error.contains("secret"),
        "{error}"
    );

    // Frames under full motion, handed on one by one.
    world
        .own(
            "navigate",
            json!({"sessionId": "_you", "url": format!("{base}/moving")}),
        )
        .await
        .unwrap();
    page("Moving").await;
    world.own("watch", watch.clone()).await.unwrap();
    world.forget_events();
    let from = Instant::now();
    let (mut frames, mut bytes, mut last) = (0, 0, 0);
    while from.elapsed() < Duration::from_millis(1500) {
        let frame = world.frame("_you", Duration::from_secs(2)).await.unwrap();
        frames += 1;
        bytes += frame["data"].as_str().unwrap().len();
        let seq = frame["seq"].as_i64().unwrap();
        assert!(seq > last, "{seq} after {last}");
        last = seq;
        // Whoever joins is sent the latest again, but never after a newer one.
        world
            .own("unwatch", json!({"sessionId": "_you"}))
            .await
            .unwrap();
        world.own("watch", watch.clone()).await.unwrap();
    }
    eprintln!(
        "{} frames a second, {} KB each",
        frames * 2 / 3,
        bytes / frames / 1024
    );
    assert!(frames > 10);
    // The lease (2 s here) runs out: the frames end, though the page moves.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    world.forget_events();
    assert!(world.frame("_you", Duration::from_secs(1)).await.is_none());
    // Taken again and given back.
    world.own("watch", watch.clone()).await.unwrap();
    assert!(world.frame("_you", Duration::from_secs(2)).await.is_some());
    world
        .own("unwatch", json!({"sessionId": "_you"}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.forget_events();
    assert!(world.frame("_you", Duration::from_secs(1)).await.is_none());

    // Tabs, back, and the last one closing the Browser.
    let state = world
        .own("navigate", json!({"sessionId": "_you", "go": "back"}))
        .await
        .unwrap();
    assert_eq!(state["open"], true);
    page("Field").await;
    let state = world
        .own(
            "navigate",
            json!({"sessionId": "_you", "newTab": true, "url": format!("{base}/plain?t=Second")}),
        )
        .await
        .unwrap();
    assert_eq!(state["tabs"].as_array().unwrap().len(), 2);
    let state = world
        .when("_you", |s| s["tabs"][1]["title"] == "Second")
        .await;
    let (first, second) = (&state["tabs"][0]["id"], &state["tabs"][1]["id"]);
    assert_eq!(state["tabs"][1]["active"], true);
    let state = world
        .own("navigate", json!({"sessionId": "_you", "tab": first}))
        .await
        .unwrap();
    assert_eq!(state["tabs"][0]["active"], true);
    for tab in [second, first] {
        world
            .own("navigate", json!({"sessionId": "_you", "closeTab": tab}))
            .await
            .unwrap();
    }
    assert_eq!(world.state("_you").await, Value::Null);
    world.hub.shutdown().unwrap();
}

/// The user points at an element: what they send an agent of it finds it
/// again, is bounded, and never has what a password field holds.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_picks_an_element() {
    // Titles are read only while someone watches, here for all of the test.
    let watched = |options: &mut Options| options.browser.lease = Duration::from_secs(60);
    let Some(world) = World::with(watched).await else {
        return;
    };
    let pick = |x: f64, y: f64, picture: bool| {
        world.own(
            "pick",
            json!({"sessionId": "_you", "x": x, "y": y, "picture": picture}),
        )
    };
    let error = pick(1.0, 1.0, false).await.unwrap_err();
    assert!(error.contains("No page is open"), "{error}");
    let watch = json!({"sessionId": "_you", "width": 1000, "height": 600, "scale": 2.0});
    world.own("watch", watch).await.unwrap();
    let url = format!("http://localhost:{}/picks", world.port);
    world
        .own("navigate", json!({"sessionId": "_you", "url": url}))
        .await
        .unwrap();
    let loaded = |s: &Value| s["tabs"][0]["title"] == "Picks" && s["tabs"][0]["loading"] == false;
    world.when("_you", loaded).await;

    // Pointing at it says only what outlines it.
    let hovered = pick(50.0, 20.0, false).await.unwrap();
    assert_eq!(
        hovered,
        json!({"label": "button#save", "box": {"x": 0.0, "y": 0.0, "width": 100.0, "height": 40.0}})
    );
    let took = Instant::now();
    let save = pick(10.0, 20.0, true).await.unwrap();
    eprintln!("a pick: {:?}", took.elapsed());
    assert_eq!(save["selector"], "#save");
    assert_eq!(save["url"], url);
    let html = save["html"].as_str().unwrap();
    assert!(
        html.starts_with(r#"<button id="save" data-x="a b"><svg width="20" height="20">…</svg>"#),
        "{html}"
    );
    assert!(html.contains("&lt;now&gt;") && !html.contains("boom") && !html.contains('\n'));
    let shot = &save["picture"];
    assert_eq!((&shot["width"], &shot["height"]), (&json!(108), &json!(48)));

    let span = pick(150.0, 120.0, true).await.unwrap();
    assert_eq!(span["selector"], "span:nth-of-type(2)");
    // Inside a frame, and in a component's own tree.
    let deep = pick(550.0, 20.0, true).await.unwrap();
    assert_eq!(deep["selector"], "button.deep");
    assert_eq!(
        (&deep["box"]["x"], &deep["frame"]),
        (&json!(500.0), &json!("about:srcdoc"))
    );
    let shade = pick(550.0, 220.0, true).await.unwrap();
    assert_eq!(
        (&shade["selector"], &shade["host"]),
        (&json!("button"), &json!("x-box"))
    );
    // What is on screen of something large.
    let tall = pick(720.0, 550.0, true).await.unwrap();
    assert_eq!(tall["picture"]["height"], 108);

    let form = pick(390.0, 290.0, true).await.unwrap();
    let html = form["html"].as_str().unwrap();
    assert!(html.contains(r#"name="nick" value="ann""#), "{html}");
    assert!(
        !html.contains("attr-secret") && !html.contains("form-token"),
        "{html}"
    );
    assert!(form["picture"].is_object(), "dots are no secret");

    // Typed, and repeated by the page in its HTML and its words.
    let write = |events: Value| world.own("input", json!({"sessionId": "_you", "events": events}));
    let mouse =
        |kind: &str| json!({"type": "mouse", "kind": kind, "x": 50, "y": 215, "button": "left"});
    write(
        json!([mouse("down"), mouse("up"), {"type": "key", "key": "End"},
        {"type": "text", "text": "hunter2 x"}]),
    )
    .await
    .unwrap();
    let typed = |n: usize| move |s: &Value| s["tabs"][0]["title"] == format!("Typed {n}");
    let length = "attr-secrethunter2 x".len();
    world.when("_you", typed(length)).await;
    let form = pick(390.0, 290.0, true).await.unwrap();
    assert!(!form.to_string().contains("hunter2"), "{form}");
    assert!(form["picture"].is_object());
    let said = pick(200.0, 330.0, true).await.unwrap();
    assert_eq!(
        said["html"],
        r#"<p id="said" data-typed="[hidden]">You wrote [hidden]</p>"#
    );
    // Its words are in the picture, so there is none.
    assert_eq!(
        (&said["withheld"], &said["picture"]),
        (&json!(true), &Value::Null)
    );
    // Shown in letters by the page, it is a password still.
    write(json!([{"type": "text", "text": "!"}])).await.unwrap();
    world.when("_you", typed(length + 1)).await;
    let shown = pick(50.0, 215.0, true).await.unwrap();
    assert!(!shown.to_string().contains("hunter2"), "{shown}");
    assert_eq!(shown["withheld"], true, "{shown}");
    // Next to it, but not in the picture.
    assert!(pick(10.0, 20.0, true).await.unwrap()["picture"].is_object());

    // The third of many with one name, and a form whose fields are called
    // like what every element has.
    let third = pick(50.0, 450.0, true).await.unwrap();
    assert_eq!(
        third["selector"],
        r#"[data-testid="row"]:nth-of-type(3) > i"#
    );
    let odd = pick(400.0, 450.0, true).await.unwrap();
    assert_eq!(odd["label"], "form#odd", "{odd}");
    assert!(
        odd["html"]
            .as_str()
            .unwrap()
            .contains(r#"name="attributes""#)
    );

    // Something chosen is nothing typed, and an unseen frame hides nothing.
    let click = |x: i32, y: i32| {
        ["down", "up"]
            .map(|kind| json!({"type": "mouse", "kind": kind, "x": x, "y": y, "button": "left"}))
    };
    write(json!(click(300, 568))).await.unwrap();
    let mut size = pick(395.0, 580.0, true).await.unwrap();
    let from = Instant::now();
    while !size["html"].as_str().unwrap().contains("Large\"") {
        assert!(from.elapsed() < Duration::from_secs(10), "{size}");
        tokio::time::sleep(Duration::from_millis(30)).await;
        size = pick(395.0, 580.0, true).await.unwrap();
    }
    assert_eq!(size["label"], "select#size");
    assert!(size["picture"].is_object(), "{size}");

    let type_in = |x: i32, y: i32, text: &str| {
        let mouse =
            |kind: &str| json!({"type": "mouse", "kind": kind, "x": x, "y": y, "button": "left"});
        write(json!([mouse("down"), mouse("up"), {"type": "text", "text": text}]))
    };
    // Drawn as dots, whatever its type.
    type_in(300, 495, "tr0mbone").await.unwrap();
    let dotted = pick(300.0, 495.0, true).await.unwrap();
    assert!(!dotted.to_string().contains("tr0mbone"), "{dotted}");
    // In a component closed to scripts, and then shown in letters.
    type_in(550, 415, "p1ccolo").await.unwrap();
    let shut = pick(550.0, 415.0, true).await.unwrap();
    assert!(!shut.to_string().contains("p1ccolo"), "{shut}");
    assert_eq!(shut["withheld"], true, "{shut}");
    // In a frame, and repeated around it: in words, in a component, in the
    // address.
    type_in(550, 315, "c0rnet").await.unwrap();
    for (x, y) in [(50.0, 510.0), (20.0, 560.0)] {
        let said = pick(x, y, true).await.unwrap();
        assert!(!said.to_string().contains("c0rnet"), "{said}");
        assert_eq!(said["withheld"], true, "{said}");
        let told = said["url"].as_str().unwrap();
        assert!(told.ends_with("/picks?q=hidden&password=hidden"), "{told}");
    }
    // The next page may still have it.
    let url = format!("http://localhost:{}/plain?t=c0rnet", world.port);
    world
        .own("navigate", json!({"sessionId": "_you", "url": url}))
        .await
        .unwrap();
    let there = |s: &Value| s["tabs"][0]["title"] == "c0rnet" && s["tabs"][0]["loading"] == false;
    world.when("_you", there).await;
    let next = pick(20.0, 25.0, true).await.unwrap();
    assert!(!next.to_string().contains("c0rnet"), "{next}");
    assert_eq!(next["withheld"], true, "{next}");
    world.hub.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn browsers_are_apart_and_outlive_neither_a_crash_nor_the_hub() {
    let Some(world) = World::new().await else {
        return;
    };
    let (one, two) = (world.agent("one").await, world.agent("two").await);
    assert_eq!(
        running(&world.mark).0,
        Vec::<i32>::new(),
        "started too early"
    );
    // At once: both wait for the same Chromium.
    let (a, b) = tokio::join!(one.open("/remember"), two.open("/who"));
    a.unwrap();
    b.unwrap();
    assert_eq!(one.open("/who").await.unwrap()["title"], "");
    assert!(one.tree().await.contains("who=me"));
    two.open("/who").await.unwrap();
    assert!(two.tree().await.contains("cookies: none"));
    let mut claimed = json!({"callerSessionId": "one"});
    let theirs = two.call("snapshot", claimed.take()).await.unwrap();
    assert!(theirs["tree"].as_str().unwrap().contains("none"));

    // A window the page opens is a new, active tab in its own Browser.
    one.open("/").await.unwrap();
    let popup = one.act("click", "Open window", json!({})).await.unwrap();
    assert_eq!(popup["title"], "Popup");
    assert_eq!(popup["tabs"].as_array().unwrap().len(), 2);
    assert!(
        popup["note"].as_str().unwrap().contains("new tab"),
        "{popup}"
    );
    assert_eq!(
        world.state("two").await["tabs"].as_array().unwrap().len(),
        1
    );
    let first = popup["tabs"][0]["id"].clone();

    // So is the one of a link, which starts apart from the page it is on.
    one.call("open", json!({"tab": first})).await.unwrap();
    let linked = one.act("click", "New tab", json!({})).await.unwrap();
    assert_eq!(linked["title"], "Linked", "{linked}");
    let tab = linked["tabs"][2]["id"].clone();
    one.call("close", json!({"tab": tab})).await.unwrap();
    let switched = one.call("open", json!({"tab": first})).await.unwrap();
    assert_eq!(switched["title"], "Form");
    one.act("click", "button Save", json!({})).await.unwrap();
    let error = one.call("open", json!({"tab": "t99"})).await.unwrap_err();
    assert!(error.contains("no tab t99"), "{error}");
    one.call("close", json!({"tab": first})).await.unwrap();
    assert_eq!(world.state("one").await["tabs"][0]["title"], "Popup");

    // Chromium dies. The next open starts another.
    let (pids, profile) = running(&world.mark);
    let profile = profile.unwrap();
    assert!(profile.exists() && !pids.is_empty());
    let line = |pid: &i32| std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    for pid in &pids {
        if !String::from_utf8_lossy(&line(pid)).contains("--type=") {
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
    }
    let state = world.when("one", |s| s["open"] == false).await;
    assert!(
        state["error"].as_str().unwrap().contains("stopped"),
        "{state}"
    );
    // It is still said when someone looks later.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(world.state("one").await["error"], state["error"]);
    let error = one.call("snapshot", json!({})).await.unwrap_err();
    assert!(error.contains("No page is open"), "{error}");
    assert_eq!(one.open("/").await.unwrap()["title"], "Form");
    assert!(world.state("one").await["error"].is_null());
    let (pids, second) = running(&world.mark);
    let second = second.unwrap();
    assert!(second != profile && !profile.exists());
    assert!(pids.len() > 2, "no helpers? {pids:?}");

    // The hub ends while a page loads and nothing of it is left.
    let late = async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        world.hub.shutdown().unwrap();
    };
    let from = Instant::now();
    let _ = tokio::join!(
        tokio::time::timeout(Duration::from_secs(5), one.open("/")),
        late
    );
    let gone = |pid: &i32| {
        // A zombie its own parent has yet to reap runs nothing.
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .map_or(true, |stat| stat.contains(") Z "))
    };
    while !pids.iter().all(gone) || second.exists() {
        assert!(
            from.elapsed() < Duration::from_secs(5),
            "Chromium outlived the hub"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    eprintln!("shutdown left nothing after {:?}", from.elapsed());
    assert_eq!(running(&world.mark).0, Vec::<i32>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_browser_ends_with_its_session() {
    let _engine = crate::ENGINE.lock().await;
    let Some(program) = chromium() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (mut options, mark) = options(dir.path(), &program);
    options.home_dir = Some(dir.path().into());
    let backend = Backend::start(
        ServeConfig {
            host: "127.0.0.1".into(),
            hook_port: 0,
            api_port: 0,
            db_path: dir.path().join("sessions.db"),
        },
        EngineOptions {
            usage_poll_on_boot: Some(false),
        },
        options,
    )
    .await
    .unwrap();
    let owner = Client::connect(&backend.handle()).await.unwrap();
    let shell = owner
        .call(
            "terminals.create",
            json!({"shell": "/bin/sh", "cwd": dir.path()}),
        )
        .await
        .unwrap();
    let id = shell["sessionId"].as_str().unwrap();
    let (port, _) = site().await;
    let url = format!("http://localhost:{port}/plain?t=Here");
    // The hub lists a new Session a moment after it starts.
    let from = Instant::now();
    let state = loop {
        let params = json!({"sessionId": id, "url": url});
        match call(&owner, "navigate", params).await {
            Ok(state) => break state,
            Err(error) => assert!(from.elapsed() < Duration::from_secs(10), "{error}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(state["open"], true);
    // A quiet Session keeps its Browser.
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let list = call(&owner, "list", json!({})).await.unwrap();
    assert_eq!(list["browsers"][0]["tabs"][0]["title"], "Here");
    owner
        .call(
            "sessions.terminalInput",
            json!({"sessionId": id, "data": "exit\r"}),
        )
        .await
        .unwrap();
    let from = Instant::now();
    while call(&owner, "list", json!({})).await.unwrap()["browsers"] != json!([]) {
        assert!(
            from.elapsed() < Duration::from_secs(10),
            "the Browser stayed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("closed {:?} after its session", from.elapsed());
    assert!(!running(&mark).0.is_empty(), "Chromium stays for the next");
    backend.shutdown().await.unwrap();
    assert_eq!(running(&mark).0, Vec::<i32>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_page_can_hang_an_agent_and_an_idle_chromium_ends() {
    let idle = Duration::from_secs(2);
    let Some(world) = World::with(|options| options.browser.idle_exit = idle).await else {
        return;
    };
    let agent = world.agent("worker").await;
    let quick = |from: Instant, limit: u64| {
        let took = from.elapsed();
        assert!(took < Duration::from_secs(limit), "{took:?}");
    };

    // Frames of another Site: one wants a password, one tries this hub.
    let hub_port = world.bus.rsplit(':').next().unwrap().replace("/bus", "");
    let from = Instant::now();
    let page = agent.open(&format!("/outside?{hub_port}")).await.unwrap();
    eprintln!("a page with frames of other sites: {:?}", from.elapsed());
    assert_eq!(
        (&page["title"], &page["loading"]),
        (&json!("Outside"), &json!(false))
    );
    let wait = json!({"action": "wait", "text": "socket-blocked", "ms": 5000});
    agent.call("act", wait).await.unwrap();
    let said = agent.js("said.textContent").await.to_string();
    assert!(
        said.contains("fetch-blocked") && !said.contains("reached"),
        "{said}"
    );
    quick(from, 8);

    // One that does not want to be left, once someone has clicked in it.
    agent.open("/").await.unwrap();
    agent
        .js("addEventListener('beforeunload', e => { e.preventDefault(); e.returnValue = 'x'; }); 0")
        .await;
    agent.act("click", "Newsletter", json!({})).await.unwrap();
    let from = Instant::now();
    assert_eq!(agent.open("/plain?t=Left").await.unwrap()["title"], "Left");
    quick(from, 5);

    // One that never answers again.
    agent.js("setTimeout(() => { for (;;); }, 50), 0").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let from = Instant::now();
    assert_eq!(agent.open("/").await.unwrap()["title"], "Form");
    eprintln!("out of an endless loop: {:?}", from.elapsed());
    quick(from, 10);

    // One whose process dies.
    for pid in running(&world.mark).0 {
        let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        if String::from_utf8_lossy(&line).contains("--type=renderer") {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    let crashed = |s: &Value| s["error"].as_str().is_some_and(|e| e.contains("crashed"));
    world.when("worker", crashed).await;
    let error = agent.call("snapshot", json!({})).await.unwrap_err();
    assert!(error.contains("crashed"), "{error}");
    let again = agent.call("open", json!({"go": "reload"})).await.unwrap();
    assert_eq!(again["title"], "Form");
    assert!(agent.tree().await.contains("Save"));
    assert!(world.state("worker").await["error"].is_null());

    // A Session the hub does not list has no end to see, so idling is it;
    // then Chromium ends too, and starts again when it is wanted.
    let from = Instant::now();
    while !running(&world.mark).0.is_empty() {
        quick(from, 15);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("an idle Chromium ended after {:?}", from.elapsed());
    assert_eq!(agent.open("/").await.unwrap()["title"], "Form");
    world.hub.shutdown().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agents_run_is_recorded_without_what_the_user_does() {
    let Some(world) = World::new().await else {
        return;
    };
    let agent = world.agent("worker").await;
    let own = json!({"sessionId": "_you", "url": format!("{}/", agent.base)});
    world.own("navigate", own).await.unwrap();
    agent.open("/").await.unwrap();
    let password = json!({"text": "hunter2"});
    agent
        .act("type", "textbox Password", password)
        .await
        .unwrap();
    agent.act("click", "button Save", json!({})).await.unwrap();
    let id = world.state("worker").await["recording"].clone();
    assert!(id.is_string());

    // While the user drives, neither their page nor the agent's steps.
    let drive = json!({"sessionId": "worker", "events": [
        {"type": "wheel", "x": 50, "y": 50, "dx": 0, "dy": 300}]});
    world.own("input", drive).await.unwrap();
    agent
        .act("click", "checkbox Newsletter", json!({}))
        .await
        .unwrap();

    // Nor what they left on it, until the agent acts again: the page goes on
    // changing by itself.
    assert_eq!(world.state("worker").await["recordingPaused"], true);
    let kept = async || {
        world.own("recordings", json!({})).await.unwrap()["recordings"][0]["frames"].clone()
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before = kept().await;
    let blink = "setInterval(() => document.body.style.background = `hsl(${Date.now() % 360} 50% 90%)`, 100); 1";
    agent
        .call("evaluate", json!({"expression": blink}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(kept().await, before);

    let mut listed = Value::Null;
    for _ in 0..50 {
        listed = world.own("recordings", json!({})).await.unwrap();
        if listed["recordings"][0]["steps"] == 3 && listed["recordings"][0]["frames"] != 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let rows = listed["recordings"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the user's own browser is not recorded: {listed}"
    );
    assert_eq!(
        (&rows[0]["id"], &rows[0]["sessionId"]),
        (&id, &json!("worker"))
    );
    let run = world.own("recording", json!({"id": id})).await.unwrap();
    let labels: Vec<&str> = run["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["label"].as_str().unwrap())
        .collect();
    eprintln!(
        "{labels:?}, {} frames",
        run["frames"].as_array().unwrap().len()
    );
    assert!(labels[0].starts_with("Open "));
    // Named after the page it opened, not the empty tab it began on.
    assert_eq!(rows[0]["url"], json!(format!("{}/", agent.base)));
    assert_eq!(labels[1..], ["Type into \"Password\"", "Click \"Save\""]);
    assert!(run["steps"][2]["x"].is_number());
    for frame in run["frames"].as_array().unwrap() {
        assert_eq!(picture(&frame["data"]), (1280, 800));
    }
    // Deleted while it goes on: it is no longer said to be recorded.
    let deleted = world.own("deleteRecordings", json!({"ids": [id]})).await;
    assert_eq!(deleted.unwrap()["deleted"], 1);
    world.when("worker", |s| s["recording"].is_null()).await;

    // One that is going on when the hub ends is whole on the disk.
    let other = world.agent("other").await;
    other.open("/").await.unwrap();
    let id = world.state("other").await["recording"].clone();
    world.hub.shutdown().unwrap();
    let folder = world.dir.path().join("hub/browser-recordings");
    let meta = folder.join(id.as_str().unwrap()).join("meta.json");
    let from = Instant::now();
    let ended = || {
        let text = std::fs::read_to_string(&meta).unwrap_or_default();
        serde_json::from_str::<Value>(&text).is_ok_and(|meta| meta["endedAt"].is_number())
    };
    while !ended() {
        assert!(from.elapsed() < Duration::from_secs(5), "never ended");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    eprintln!("its end was written {:?} after the hub's", from.elapsed());
}

/// The browser of a linked machine's agent, shown and used from this one: only
/// when that machine's owner lets this link, never the owner's own, and only
/// while someone here looks.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_machine_shows_an_agents_browser_only_when_its_owner_lets_it() {
    use workspacer_hub::federation::Peer;
    let Some(studio) = World::new().await else {
        return;
    };
    let link = auth::mint(&studio.tokens, Scope::Operator, "for desk").unwrap();
    let narrow = auth::mint(&studio.tokens, Scope::Triage, "narrow").unwrap();
    let worker = studio.agent("worker").await;
    worker.open("/").await.unwrap();

    let here = studio.dir.path().join("here.json");
    let agent_here = auth::mint(&here, Scope::Operator, "session:mine").unwrap();
    let mut options = Options::default();
    options.token = "desk-owner".into();
    options.listen = Some("127.0.0.1:0".parse().unwrap());
    options.scoped_tokens = Some(here);
    options.federation_peers = [
        ("studio", link.token.as_str()),
        ("narrow", narrow.token.as_str()),
        ("host", "browser-owner"),
    ]
    .map(|(name, token)| Peer {
        name: name.into(),
        url: studio.bus.clone(),
        token: token.into(),
        dispatch: false,
    })
    .into();
    let desk = Hub::start(options).unwrap();
    let bus = format!("ws://{}/bus", desk.ready().await.unwrap().unwrap());
    let owner = Client::connect_remote(&bus, "desk-owner").await.unwrap();
    let linked = |count: usize| {
        let owner = owner.clone();
        async move {
            let from = Instant::now();
            loop {
                let peers = owner.call("federation.peers", json!({})).await.unwrap();
                let up = { peers.as_array().unwrap().iter() }.filter(|p| p["connected"] == true);
                if up.count() == count {
                    return;
                }
                assert!(from.elapsed() < Duration::from_secs(20), "{peers}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };
    linked(3).await;
    let far = |peer: &'static str, method: &'static str, params: Value| {
        let owner = owner.clone();
        async move {
            let method = format!("hub:{peer}/browser.{method}");
            let answer = owner.call(&method, params).await;
            answer.map_err(|error| error.to_string())
        }
    };
    let watch = json!({"sessionId": "worker", "width": 800, "height": 500, "scale": 1.0});

    // Full control is not enough: the owner there has not let it.
    let refused = far("studio", "watch", watch.clone()).await.unwrap_err();
    let id: String = link.id().chars().take(12).collect();
    let how = format!("workspacer token browsers {id}");
    assert!(refused.contains(&how), "{refused}");
    let refused = far("narrow", "watch", watch.clone()).await.unwrap_err();
    assert!(refused.contains("Full control"), "{refused}");
    let refused = far("host", "watch", watch.clone()).await.unwrap_err();
    assert!(refused.contains("machine's own token"), "{refused}");
    // Nor can it be given to what is no link with Full control.
    assert!(auth::let_show_browsers(&studio.tokens, &narrow.id(), true).is_err());

    // The link connects again with the right.
    auth::let_show_browsers(&studio.tokens, &link.id(), true).unwrap();
    // One that asks for more than a Workspacer hub does.
    let (mut greedy, _) = tokio_tungstenite::connect_async(format!(
        "{}?peer=1&hubProtocol={}&token={}",
        studio.bus,
        workspacer_kernel::HUB_PROTOCOL,
        link.token
    ))
    .await
    .unwrap();
    use futures_util::{SinkExt, StreamExt};
    let all = json!({"op": "subscribe", "topics": ["browser.*"]});
    greedy.send(all.to_string().into()).await.unwrap();
    let (heard, mut told) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(frame)) = greedy.next().await {
            let frame = frame.into_text().unwrap_or_default();
            let frame: Value = serde_json::from_str(&frame).unwrap_or_default();
            if frame["event"]["type"]
                .as_str()
                .is_some_and(|t| t.starts_with("browser."))
            {
                let _ = heard.send(frame["event"].clone());
            }
        }
    });
    let from = Instant::now();
    let mut events = owner.events();
    let key = "hub:studio/worker";
    let topics = ["browser.changed".into(), "browser.frame.*".into()];
    owner.topics(topics.into()).await.unwrap();
    let state = loop {
        match far("studio", "watch", watch.clone()).await {
            Ok(state) => break state,
            Err(error) => assert!(from.elapsed() < Duration::from_secs(20), "{error}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(state["open"], true);

    // Its picture and its state come under the key it has here.
    async fn next(events: &mut Receiver<Event>, wanted: impl Fn(&Event) -> bool) -> Event {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Ok(event) = events.recv().await
                    && event.topic.starts_with("browser.")
                {
                    let session = event.data.as_ref().unwrap()["sessionId"].as_str();
                    assert!(
                        session.is_none_or(|id| id == "hub:studio/worker"),
                        "{event:?}"
                    );
                    if wanted(&event) {
                        return event;
                    }
                }
            }
        })
        .await
        .expect("the event")
    }
    let topic = format!("browser.frame.{key}");
    // A link that connected again dropped what it was asked for: a client
    // watches every few seconds, and so does this.
    let keep = {
        let (owner, watch) = (owner.clone(), watch.clone());
        tokio::spawn(async move {
            loop {
                let _ = owner.call("hub:studio/browser.watch", watch.clone()).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        })
    };
    let frame = next(&mut events, |event| {
        event.topic == topic && event.data.as_ref().unwrap()["width"] == 800
    })
    .await;
    assert_eq!(frame.hub, "studio");
    assert_eq!(picture(&frame.data.unwrap()["data"]), (800, 500));

    // It is used from here.
    let go =
        json!({"sessionId": "worker", "url": format!("http://localhost:{}/field", studio.port)});
    far("studio", "navigate", go).await.unwrap();
    next(&mut events, |event| {
        event.topic == "browser.changed"
            && event.data.as_ref().unwrap()["tabs"][0]["title"] == "Field"
            && event.data.as_ref().unwrap()["tabs"][0]["loading"] == false
    })
    .await;
    let typed = json!({"sessionId": "worker", "events": [
        {"type": "mouse", "kind": "down", "x": 50, "y": 50, "clicks": 3},
        {"type": "mouse", "kind": "up", "x": 50, "y": 50, "clicks": 3},
        {"type": "text", "text": "from the desk"},
        {"type": "key", "key": "Enter"},
    ]});
    far("studio", "input", typed).await.unwrap();
    next(&mut events, |event| {
        event.topic == "browser.changed"
            && event.data.as_ref().unwrap()["tabs"][0]["title"] == "submitted from the desk"
    })
    .await;

    // The owner's own browser there, and everything else of `browser.*`.
    studio
        .own("watch", json!({"sessionId": "_you"}))
        .await
        .unwrap();
    let own = json!({"sessionId": "_you", "url": format!("http://localhost:{}/", studio.port)});
    studio.own("navigate", own.clone()).await.unwrap();
    assert!(
        far("studio", "watch", json!({"sessionId": "_you"}))
            .await
            .is_err()
    );
    assert!(far("studio", "navigate", own).await.is_err());
    for method in [
        "list",
        "pick",
        "decideSite",
        "forgetSite",
        "end",
        "recordings",
        "recording",
        "deleteRecordings",
    ] {
        let refused = far("studio", method, json!({"sessionId": "worker"})).await;
        assert!(refused.unwrap_err().contains("owner-only"), "{method}");
    }
    // An agent here holds Full control too, and sees none of it.
    let agent = Client::connect_remote(&bus, &agent_here.token)
        .await
        .unwrap();
    let refused = agent.call("hub:studio/browser.watch", watch.clone()).await;
    assert!(refused.unwrap_err().to_string().contains("owner-only"));

    // Nobody here looks: nothing more is sent.
    keep.abort();
    let target = json!({"sessionId": "worker"});
    far("studio", "unwatch", target.clone()).await.unwrap();
    worker.open("/moving").await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut events = owner.events();
    let quiet = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Ok(event) = events.recv().await
                && event.topic.starts_with("browser.")
            {
                return event.topic;
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "{quiet:?}");

    // Whatever was asked for, the owner's own browser was in none of it.
    let mut pictures = 0;
    while let Ok(event) = told.try_recv() {
        assert!(!event.to_string().contains("_you"), "{event}");
        pictures += usize::from(event["type"] == "browser.frame.worker");
    }
    assert!(pictures > 0);

    // Taken away, it counts for the very next picture, and the next call.
    let mut shown = studio.owner.events();
    let topics = ["browser.frame.*".into()];
    studio.owner.topics(topics.into()).await.unwrap();
    studio.own("watch", watch.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), told.recv())
        .await
        .unwrap()
        .expect("a picture");
    auth::let_show_browsers(&studio.tokens, &link.id(), false).unwrap();
    while shown.try_recv().is_ok() {}
    while told.try_recv().is_ok() {}
    // What was under way may still arrive, but the connection ends by it, well
    // before the pass that reads the tokens every five seconds.
    tokio::time::timeout(Duration::from_secs(10), shown.recv())
        .await
        .unwrap()
        .unwrap();
    let ended = async { while told.recv().await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(3), ended)
        .await
        .expect("closed at once");
    assert!(far("studio", "watch", watch).await.is_err());
}
