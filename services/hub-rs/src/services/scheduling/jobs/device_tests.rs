//! What the user's own device paired with Full control may do with jobs: see
//! them and their runs, pause, resume and run them. Everything else stays
//! the owner's, and an agent's token (operator scope too) gets none of it.
use super::*;
use crate::client::Client;
use crate::{Hub, Options, auth, pairing};

async fn as_token(hub: &Hub, token: String) -> Client {
    Client::from_connection(
        hub.handle()
            .connect_authenticated(token, false)
            .await
            .unwrap(),
    )
}
fn paired(tokens: &std::path::Path, scope: auth::Scope) -> String {
    let grant = pairing::Grant {
        scope,
        drives_full_access: false,
    };
    let (code, _) = pairing::mint(tokens, grant).unwrap();
    pairing::pair(tokens, &code).unwrap().unwrap().0
}

#[tokio::test]
async fn a_full_control_device_sees_pauses_and_runs_jobs_and_changes_nothing_else() {
    let directory = tempfile::tempdir().unwrap();
    let tokens = directory.path().join("tokens.json");
    let phone = paired(&tokens, auth::Scope::Operator);
    let triage = paired(&tokens, auth::Scope::Triage);
    let agent = auth::mint(&tokens, auth::Scope::Operator, "session:worker").unwrap();
    let mut options =
        Options::default().handler("fixture.job", |_, _| async { Ok(json!({"done":true})) });
    options.jobs_file = Some(directory.path().join("jobs.json"));
    options.scoped_tokens = Some(tokens.clone());
    let hub = Hub::start(options).unwrap();
    hub.ready().await.unwrap();
    let owner = Client::connect(&hub.handle()).await.unwrap();
    let spec = json!({"name":"Nightly","enabled":true,"trigger":{"kind":"interval","everyMinutes":60},
        "action":{"kind":"call","call":{"method":"fixture.job","params":{}}}});
    let job = owner.call("jobs.upsert", spec.clone()).await.unwrap();
    let id = job["id"].clone();
    let proposal = owner.call("jobs.propose", spec.clone()).await.unwrap();

    for token in [triage, agent.token.clone()] {
        let other = as_token(&hub, token).await;
        for method in ["jobs.list", "jobs.history", "jobs.run", "jobs.upsert"] {
            assert!(
                other
                    .call(method, json!({"id":id,"enabled":false}))
                    .await
                    .is_err(),
                "{method}"
            );
        }
    }

    let device = as_token(&hub, phone.clone()).await;
    let listed = device.call("jobs.list", json!({})).await.unwrap();
    assert_eq!(listed["jobs"].as_array().unwrap().len(), 2);
    let enabled = |list: &Value| {
        let rows = list["jobs"].as_array().unwrap();
        rows.iter().find(|j| j["id"] == id).unwrap()["enabled"].clone()
    };

    // Paused by the row as it was listed, and resumed by id alone.
    let mut paused = job.clone();
    paused["enabled"] = json!(false);
    let saved = device.call("jobs.upsert", paused.clone()).await.unwrap();
    assert_eq!(
        (&saved["enabled"], &saved["action"]),
        (&json!(false), &job["action"])
    );
    assert_eq!(
        enabled(&owner.call("jobs.list", json!({})).await.unwrap()),
        false
    );
    device
        .call("jobs.upsert", json!({"id":id,"enabled":true}))
        .await
        .unwrap();
    assert_eq!(
        enabled(&owner.call("jobs.list", json!({})).await.unwrap()),
        true
    );

    assert_eq!(
        device.call("jobs.run", json!({"id":id})).await.unwrap(),
        json!({"started":true})
    );
    let runs = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let runs = device.call("jobs.history", json!({"id":id})).await.unwrap();
            if runs["runs"].as_array().is_some_and(|r| !r.is_empty()) {
                return runs;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(runs["runs"][0]["status"], "ok");

    // A new job, a changed one, an approval, a proposal and a removal are not.
    let mut changed = paused.clone();
    changed["action"]["call"]["params"] = json!({"other":true});
    let mut renamed = paused;
    renamed["name"] = json!("Other");
    let mut approved = proposal.clone();
    approved["enabled"] = json!(true);
    approved.as_object_mut().unwrap().remove("proposedBy");
    for (method, params) in [
        ("jobs.upsert", spec.clone()),
        ("jobs.upsert", changed),
        ("jobs.upsert", renamed),
        ("jobs.upsert", approved),
        ("jobs.upsert", json!({"id":proposal["id"],"enabled":true})),
        ("jobs.propose", spec),
        ("jobs.remove", json!({"id":id})),
        ("jobs.run", json!({"id":proposal["id"]})),
    ] {
        assert!(
            device.call(method, params.clone()).await.is_err(),
            "{method} {params}"
        );
    }
    let after = owner.call("jobs.list", json!({})).await.unwrap();
    assert_eq!(after["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(after["jobs"][0]["name"], "Nightly");

    // Unpaired: refused from the next call on.
    auth::save(&tokens, &[]).unwrap();
    assert!(device.call("jobs.list", json!({})).await.is_err());
    hub.shutdown().unwrap();
}
