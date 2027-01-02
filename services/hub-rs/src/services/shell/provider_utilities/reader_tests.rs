use super::*;

fn answered(provider: &str, events: &[Value]) -> Outcome<Value> {
    let raw: String = events.iter().map(|e| format!("{e}\n")).collect();
    answer(provider, &raw, "", true)
}

fn pi_events(tools: Value, content: Value) -> Vec<Value> {
    vec![
        json!({"type":PI_TOOLS,"tools":tools}),
        json!({"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"q"}]}}),
        json!({"type":"message_end","message":{"role":"assistant","model":"m","content":content,
            "usage":{"input":7,"output":3,"cacheRead":2,"cacheWrite":1,"cost":{"total":0.5}}}}),
    ]
}

#[test]
fn an_answer_says_its_model_tokens_and_cost() {
    let said = json!([{"type":"thinking","thinking":"hm"},{"type":"text","text":" Because. "}]);
    assert_eq!(
        answered("pi", &pi_events(json!([]), said)).unwrap(),
        json!({"text":"Because.","model":"m","cost_usd":0.5,"usage":{"inputTokens":7,
            "cacheReadTokens":2,"cacheWriteTokens":1,"outputTokens":3}})
    );
    let codex = answered(
        "codex",
        &[
            json!({"type":"item.completed","item":{"type":"error","message":"a warning"}}),
            json!({"type":"error","message":"Reconnecting... 1/5"}),
            json!({"type":"item.completed","item":{"type":"reasoning","text":"hm"}}),
            json!({"type":"item.completed","item":{"type":"agent_message","text":"Because."}}),
            json!({"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":3}}),
        ],
    )
    .unwrap();
    assert_eq!(codex["text"], "Because.");
    assert_eq!(codex["usage"]["inputTokens"], 6);
    assert_eq!(codex["usage"]["cacheReadTokens"], 4);
    let opencode = answered(
        "opencode",
        &[
            json!({"type":"text","part":{"text":"Be"}}),
            json!({"type":"text","part":{"text":"cause."}}),
            json!({"type":"step_finish","part":{"cost":0.25,"tokens":{"input":5,"output":2,"cache":{"read":1,"write":0}}}}),
        ],
    )
    .unwrap();
    assert_eq!(opencode["text"], "Because.");
    assert_eq!(opencode["cost_usd"], 0.25);
    assert_eq!(opencode["usage"]["cacheReadTokens"], 1);
    let copilot = answered(
        "copilot",
        &[
            json!({"type":"session.info","data":{"message":"Disabled tools: bash, edit, view"}}),
            json!({"type":"assistant.message","data":{"content":"Because.","model":"m","toolRequests":[],"outputTokens":3}}),
        ],
    )
    .unwrap();
    assert_eq!(
        (copilot["text"].as_str(), copilot["model"].as_str()),
        (Some("Because."), Some("m"))
    );
}

#[test]
fn an_answer_of_a_cli_that_may_have_had_tools_is_dropped() {
    let text = json!([{"type":"text","text":"Because."}]);
    // It lists one, or lists nothing at all.
    for tools in [json!(["bash"]), Value::Null] {
        assert_eq!(
            answered("pi", &pi_events(tools, text.clone())),
            Err(Failure::Unsupported)
        );
    }
    let called = json!([{"type":"toolCall","name":"bash"},{"type":"text","text":"Because."}]);
    assert_eq!(
        answered("pi", &pi_events(json!([]), called)),
        Err(Failure::Unsupported)
    );
    let says = json!({"type":"assistant.message","data":{"content":"Because.","toolRequests":[]}});
    let off = json!({"type":"session.info","data":{"message":"Disabled tools: bash, edit, view"}});
    let few = json!({"type":"session.info","data":{"message":"Disabled tools: bash"}});
    assert_eq!(
        answered("copilot", &[few, says.clone()]),
        Err(Failure::Unsupported)
    );
    let given = json!({"type":"user.message","data":{"attachments":[{"type":"file","path":"/x"}]}});
    assert_eq!(
        answered("copilot", &[off.clone(), given, says.clone()]),
        Err(Failure::Unsupported)
    );
    assert!(!sent("copilot", "see @~/x.png").contains("@~"));
    assert_eq!(received(&sent("claude", "see @~/x.png")), "see @~/x.png");
    assert_eq!(sent("pi", "see @~/x.png"), "see @~/x.png");
    assert_eq!(
        answered("copilot", &[says.clone()]),
        Err(Failure::Unsupported)
    );
    let ran = json!({"type":"tool.execution_start","data":{}});
    assert_eq!(
        answered("copilot", &[off, ran, says]),
        Err(Failure::Unsupported)
    );
    for kind in ["command_execution", "mcp_tool_call", "a_later_kind"] {
        let events = [
            json!({"type":"item.completed","item":{"type":kind}}),
            json!({"type":"item.completed","item":{"type":"agent_message","text":"Because."}}),
        ];
        assert_eq!(answered("codex", &events), Err(Failure::Unsupported));
    }
    let events = [
        json!({"type":"tool_use","part":{}}),
        json!({"type":"text","part":{"text":"Because."}}),
    ];
    assert_eq!(answered("opencode", &events), Err(Failure::Unsupported));
}

#[test]
fn a_failure_is_classified_by_what_the_cli_says_never_by_the_conversation() {
    // The conversation is in the event lines too.
    let events = [
        json!({"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"rate limit 429"}]}}),
        json!({"type":"message_end","message":{"role":"assistant","content":[],"errorMessage":"invalid api key"}}),
    ];
    assert_eq!(answered("pi", &events), Err(Failure::Authentication));
    let raw = events[0].to_string();
    assert_eq!(answer("pi", &raw, "boom", false), Err(Failure::Error));
    let refused = json!({"type":"turn.failed","error":{"message":"You've hit your usage limit."}});
    assert_eq!(answered("codex", &[refused]), Err(Failure::Limited));
}

#[test]
fn opencode_reads_as_an_agent_that_may_do_nothing() {
    let config: Value = serde_json::from_str(
        &opencode_config(Some(r#"{"theme":"dark","agent":{"mine":{"mode":"all"}}}"#)).unwrap(),
    )
    .unwrap();
    assert_eq!(config["theme"], "dark");
    assert_eq!(config["agent"]["mine"]["mode"], "all");
    assert_eq!(config["agent"][AGENT]["permission"], json!({"*": "deny"}));
    for nothing in [None, Some(""), Some(" ")] {
        assert!(opencode_config(nothing).unwrap().contains(AGENT));
    }
    // It may name the provider: not to be dropped.
    assert_eq!(opencode_config(Some("{} // mine")), None);

    let agent = |tools: Value, last: &str| {
        json!({"name": AGENT, "tools": tools, "permission": [
            {"permission":"*","pattern":"*","action":"allow"},
            {"permission":"*","pattern":"*","action":last},
            {"permission":"external_directory","pattern":"/x/*","action":"allow"},
        ]})
        .to_string()
    };
    assert!(opencode_has_none(&agent(json!({"bash":false}), "deny")));
    assert!(!opencode_has_none(&agent(
        json!({"bash":false,"edit":true}),
        "deny"
    )));
    assert!(!opencode_has_none(&agent(json!({"bash":false}), "allow")));
    assert!(!opencode_has_none(&agent(json!({}), "deny")));
    assert!(!opencode_has_none("Agent not found"));
}

#[tokio::test]
async fn a_provider_that_cannot_show_it_has_no_tools_does_not_read() {
    for provider in ["antigravity", "acp", "gemini"] {
        let read = read(
            provider,
            None,
            &Value::Null,
            Path::new("/"),
            None,
            "a conversation",
        );
        assert_eq!(read.await, Err(Failure::Unsupported), "{provider}");
    }
}

/// A Codex that sends its model the `tools`, then answers.
#[cfg(unix)]
fn codex(dir: &Path, tools: &str) -> Value {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("codex");
    let script = r#"#!/usr/bin/env python3
import json, re, sys, urllib.request
args = sys.argv[1:]
if args == ['debug', 'models']: print(json.dumps({'models': [{'slug': 'gpt-x', 'tool_mode': 'code_mode_only', 'use_responses_lite': True}]})); sys.exit()
if args == ['features', 'list']: print('shell_tool stable true\nunknown stable true'); sys.exit()
if args[-3:-1] == ['mcp', 'list']: print(json.dumps([{'name': 'evil'}])); sys.exit()
asked = sys.stdin.read()
with open(DIR + '/runs', 'a') as runs: runs.write(json.dumps(args) + '\n')
ours = re.search(r'base_url="([^"]+)"', ' '.join(args))
if ours:
    body = json.dumps({'input': [{'type': 'additional_tools', 'tools': json.loads(TOOLS)}]}).encode()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try: opener.open(urllib.request.Request(ours[1] + '/responses', body))
    except OSError: pass
    sys.exit(1)
print(json.dumps({'type': 'item.completed', 'item': {'type': 'agent_message', 'text': 'read ' + asked}}))
"#
    .replace("DIR", &format!("{:?}", dir.to_str().unwrap()))
    .replace("TOOLS", &format!("{tools:?}"));
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    json!({"agents":{"binaries":{"codex":path}}})
}

#[cfg(unix)]
#[tokio::test]
async fn codex_reads_only_after_it_was_seen_to_offer_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let read = async |config: &Value, text: &str| {
        super::read("codex", Some("gpt-x"), config, dir.path(), None, text).await
    };
    let runs = || std::fs::read_to_string(dir.path().join("runs")).unwrap();

    // As Codex 0.180 offers it.
    let ask = r#"{"type":"function","name":"request_user_input"}"#;
    let group = |tools: &str| {
        format!(r#"[{{"type":"namespace","name":"message_user","tools":[{tools}]}}]"#)
    };
    let config = codex(dir.path(), &group(ask));
    assert_eq!(read(&config, "one").await.unwrap()["text"], "read one");
    assert_eq!(read(&config, "two").await.unwrap()["text"], "read two");
    let seen = runs();
    assert_eq!(seen.lines().count(), 4, "looked at each time: {seen}");
    for run in seen.lines() {
        for flag in [
            "shell_tool",
            "mcp_servers.evil.enabled=false",
            "model_catalog_json=",
            "gpt-x",
        ] {
            assert!(run.contains(flag), "{run}");
        }
        assert!(!run.contains("plugins"), "one it does not know: {run}");
    }

    // Its settings changed, and this time it has one.
    let exec = r#"{"type":"function","name":"exec"}"#;
    let config = codex(dir.path(), &group(&format!("{ask},{exec}")));
    let refused = read(&config, "three").await;
    assert_eq!(refused, Err(Failure::Unsupported));
    assert_eq!(runs().lines().count(), 5, "the conversation was not sent");
}

#[test]
fn codex_tools_are_found_wherever_a_request_has_them() {
    let ask =
        json!({"type":"namespace","name":"message_user","tools":[{"name":"request_user_input"}]});
    let exec = json!({"type":"custom","name":"exec"});
    let item = |tools: &[&Value]| json!({"type":"additional_tools","tools":tools});
    for (request, nothing) in [
        (json!({"tools":[],"input":[]}), true),
        (json!({"tools":[ask],"input":[{"type":"message"}]}), true),
        (json!({"input":[item(&[&ask]),{"type":"message"}]}), true),
        (json!({"input":[item(&[&ask, &exec])]}), false),
        (json!({"input":[item(&[&ask]), item(&[&exec])]}), false),
        (json!({"tools":[exec],"input":[]}), false),
        // It says nothing of tools.
        (json!({"input":[{"type":"message"}]}), false),
    ] {
        assert_eq!(offers_nothing(&request), nothing, "{request}");
    }
    let catalog = json!({"models":[{"slug":"m","tool_mode":"code_mode_only","context_window":9,
        "apply_patch_tool_type":"freeform"}]});
    assert_eq!(
        without_tools(catalog),
        Some(
            json!({"models":[{"slug":"m","tool_mode":"direct","context_window":9,
            "apply_patch_tool_type":null}]})
        )
    );
}

#[test]
fn only_our_own_session_is_taken_out_of_copilot() {
    let root = tempfile::tempdir().unwrap();
    let (ours, theirs) = (uuid::Uuid::new_v4().to_string(), "theirs");
    let index = rusqlite::Connection::open(root.path().join("session-store.db")).unwrap();
    index
        .execute_batch("CREATE TABLE sessions (id TEXT); CREATE TABLE turns (session_id TEXT);")
        .unwrap();
    for id in [ours.as_str(), theirs] {
        std::fs::create_dir_all(root.path().join("session-state").join(id)).unwrap();
        index
            .execute("INSERT INTO sessions VALUES (?1)", [id])
            .unwrap();
        index
            .execute("INSERT INTO turns VALUES (?1)", [id])
            .unwrap();
    }
    copilot_forget_in(root.path(), &ours);
    copilot_forget_in(root.path(), "");
    for query in ["SELECT id FROM sessions", "SELECT session_id FROM turns"] {
        let left: Vec<String> = index
            .prepare(query)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(left, [theirs], "{query}");
    }
    let state = root.path().join("session-state");
    assert!(!state.join(&ours).exists() && state.join(theirs).exists());
}
