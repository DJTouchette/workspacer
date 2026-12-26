//! Two agents of one project, each with its session's token, share its notes
//! through the facade; the user's client reads and deletes them.
use serde_json::{Value, json};
use workspacer_hub::{
    Hub, Options,
    auth::{self, Scope},
    client::Client,
};

struct World {
    hub: Hub,
    bus: String,
    mcp: String,
    tokens: std::path::PathBuf,
    config: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.yaml"),
            "agents:\n  sharedMemory: true\n",
        )
        .unwrap();
        let tokens = dir.path().join("tokens.json");
        let mut options = Options::default();
        options.token = "memory-owner".into();
        options.scoped_tokens = Some(tokens.clone());
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        options.mcp_listen = Some("127.0.0.1:0".parse().unwrap());
        options.data_dir = Some(dir.path().join("hub"));
        options.config_dir = Some(config.clone());
        let hub = Hub::start(options).unwrap();
        let address = hub.ready().await.unwrap().unwrap();
        let status = hub.handle().status().borrow().clone();
        let workspacer_hub::Status::Ready {
            mcp_address: Some(mcp),
            ..
        } = status
        else {
            panic!("no facade: {status:?}");
        };
        Self {
            hub,
            bus: format!("ws://{address}/bus"),
            mcp: format!("http://{mcp}/mcp"),
            tokens,
            config,
            _dir: dir,
        }
    }

    /// As services/launch/session_facade.rs mints one for each agent.
    fn session(&self, id: &str, project: Option<&str>) -> String {
        let label = format!("session:{id}");
        let record = auth::mint(&self.tokens, Scope::Operator, &label).unwrap();
        auth::update_records(&self.tokens, |records| {
            let row = records.last_mut().unwrap();
            row.metadata.insert("plugins".into(), json!(["*"]));
            if let Some(project) = project {
                let access = json!({"project": project, "provider": "claude"});
                row.metadata.insert("memory".into(), access);
            }
            Ok(())
        })
        .unwrap();
        record.token
    }

    async fn client(&self, token: &str) -> Client {
        Client::connect_remote(&self.bus, token).await.unwrap()
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> Value {
        reqwest::Client::new()
            .post(&self.mcp)
            .bearer_auth(token)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn tools(&self, token: &str) -> Vec<String> {
        self.rpc(token, "tools/list", json!({})).await["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .filter(|name| name.starts_with("memory_"))
            .collect()
    }

    /// One MCP tool call as `token`: its answer, or its error's text.
    async fn tool(&self, token: &str, name: &str, arguments: Value) -> Result<Value, String> {
        let answer = self
            .rpc(
                token,
                "tools/call",
                json!({"name": name, "arguments": arguments}),
            )
            .await;
        if answer["result"]["isError"] == true || answer.get("error").is_some() {
            return Err(answer.to_string());
        }
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        Ok(serde_json::from_str(text).unwrap())
    }
}

#[tokio::test]
async fn agents_share_a_projects_notes_and_the_user_can_delete_them() {
    let world = World::new().await;
    let one = world.session("one", Some("/project"));
    let two = world.session("two", Some("/project"));
    let elsewhere = world.session("elsewhere", Some("/other"));
    let without = world.session("without", None);

    assert_eq!(world.tools(&one).await.len(), 3);
    // Not launched with it: no tools, no schemas to pay for, and no way in.
    assert!(world.tools(&without).await.is_empty());
    assert!(world.tools("memory-owner").await.is_empty());
    let note = json!({"scope": "project", "key": "fixtures", "text": "Run make fixtures before the tests."});
    assert!(
        world
            .tool(&without, "memory_note", note.clone())
            .await
            .unwrap_err()
            .contains("unknown or unavailable")
    );
    let help = world
        .rpc(
            &without,
            "tools/call",
            json!({"name": "help", "arguments": {}}),
        )
        .await;
    assert!(!help.to_string().contains("memory"), "{help}");

    let saved = world.tool(&one, "memory_note", note).await.unwrap();
    let recall = json!({"query": "tests"});
    let found = world.tool(&two, "memory_recall", recall.clone()).await;
    assert_eq!(found.unwrap()["notes"][0]["id"], saved["id"]);
    let found = world.tool(&elsewhere, "memory_recall", recall).await;
    assert_eq!(found.unwrap()["notes"], json!([]));

    // What is about the user is read in every project.
    let habit = json!({"scope": "user", "key": "bun", "text": "The user wants bun, never npm."});
    let habit = world.tool(&one, "memory_note", habit).await.unwrap();
    let found = world.tool(&elsewhere, "memory_recall", json!({"query": "npm"}));
    assert_eq!(found.await.unwrap()["notes"][0]["scope"], "user");
    world
        .tool(&elsewhere, "memory_forget", json!({"id": habit["id"]}))
        .await
        .unwrap();

    // A password is refused, and the refusal does not repeat it.
    let secret = json!({"scope": "project", "key": "staging", "text": "Basic auth is orders:Tangerine-4417-fox"});
    let refusal = world.tool(&one, "memory_note", secret).await.unwrap_err();
    assert!(refusal.contains("not saved") && !refusal.contains("Tangerine"));

    // On the bus a session is who its token says, whatever it claims.
    let bus = world.client(&elsewhere).await;
    let claim = json!({"callerSessionId": "one"});
    let list = bus.call("memory.list", claim).await.unwrap();
    assert_eq!(list, json!({"user": [], "projects": []}));
    let theirs = json!({"id": saved["id"], "callerSessionId": "one"});
    assert!(bus.call("memory.forget", theirs).await.is_err());
    let bus = world.client(&without).await;
    assert!(bus.call("memory.list", json!({})).await.is_err());

    // A device with less than operator scope reads nothing.
    let viewer = auth::mint(&world.tokens, Scope::View, "phone").unwrap();
    let viewer = world.client(&viewer.token).await;
    assert!(viewer.call("memory.list", json!({})).await.is_err());

    let owner = world.client("memory-owner").await;
    let list = owner.call("memory.list", json!({})).await.unwrap();
    assert_eq!(list["projects"][0]["project"], "/project");
    assert_eq!(list["projects"][0]["notes"][0]["sessionId"], "one");

    // Switched off, a running session saves nothing more.
    std::fs::write(world.config.join("config.yaml"), "agents: {}\n").unwrap();
    owner.call("config.reload", json!({})).await.unwrap();
    let late = json!({"scope": "project", "key": "late", "text": "One more."});
    let late = world.tool(&one, "memory_note", late).await.unwrap_err();
    assert!(late.contains("turned the shared memory off"));

    let gone = json!({"id": saved["id"]});
    owner.call("memory.forget", gone).await.unwrap();
    let list = owner.call("memory.list", json!({})).await.unwrap();
    assert_eq!(list, json!({"user": [], "projects": []}));
    world.hub.shutdown().unwrap();
}
