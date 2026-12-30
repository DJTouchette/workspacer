//! Provenance rewriting shared by local and remote capability dispatch.
use crate::auth::{Identity, Kind, spawn_keys};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;

// encoding/json's legacy spawn guard used strings.ToLower, which maps each
// rune independently. Rust str::to_lowercase applies contextual final sigma and
// expands dotted I; neither may change which two authority keys collide.
fn lower_key(key: &str) -> String {
    key.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// Who may ask for what a session's move does. `moves.*` is for a linked hub
/// with Full control: a client's own call for another hub
/// (`hub:<peer>/moves.*`) is refused here too. `sessions.move*` is for the
/// user. An agent is neither, whatever its credential or the way it connects.
fn move_caller(identity: &Identity, method: &str) -> Result<()> {
    let user = matches!(
        method,
        "sessions.moveCheck"
            | "sessions.move"
            | "sessions.moves"
            | "sessions.moveResume"
            | "sessions.moveCancel"
    );
    if !user && !method.starts_with("moves.") {
        return Ok(());
    }
    let agents = match &identity.kind {
        Kind::Host => false,
        Kind::Scoped(record) => record.facade_authority || record.label.starts_with("session:"),
        Kind::Plugin { .. } => true,
    };
    if agents || identity.scope() != "operator" || identity.federated == user {
        bail!(
            "{method}: not authorized. Only you can move a session, with Full control on both computers"
        );
    }
    Ok(())
}

pub(crate) fn sanitize(identity: &Identity, method: &str, mut params: Value) -> Result<Value> {
    // A third entry exists only in unit-test builds. The transport regression
    // proves dispatch uses this shared entry point rather than a copied list.
    #[cfg(test)]
    if method == "test.thirdSanitizer" {
        if let Some(map) = params.as_object_mut() {
            map.remove("secret");
            let passes = map.entry("sanitizerPasses").or_insert_with(|| json!([]));
            passes
                .as_array_mut()
                .unwrap()
                .push(json!(identity.federated));
        }
        return Ok(params);
    }
    if method == "workflows.request" && !identity.may_assert_session() {
        bail!("Fleet workflow management is local host only");
    }
    move_caller(identity, method)?;
    if method == "agents.dispatchReplay" {
        let map = params
            .as_object_mut()
            .ok_or_else(|| anyhow!("invalid replay"))?;
        map.retain(|key, _| !key.eq_ignore_ascii_case("originKey"));
        map.insert("originKey".into(), json!(identity.token_id));
        return Ok(params);
    }
    // The Lookout's tools, and an agent's sendMessage, name their caller's
    // session: the facade stamps it from the session credential, and only
    // an identity that may assert a session (the hub's own connections and
    // the facade's delegated one) keeps it. An operator credential (a
    // paired device, a hand-minted token) is trusted but asserts nothing:
    // the Lookout's id is public in lookout.status.
    if (method.starts_with("lookout.") || method == "sessions.sendMessage")
        && !identity.may_assert_session()
    {
        if let Some(map) = params.as_object_mut() {
            map.retain(|key, _| !key.eq_ignore_ascii_case("callerSessionId"));
        }
        return Ok(params);
    }
    // A ticket proposal, the built-in browser an agent drives, the
    // boards it makes, and what a
    // session may do with the shared memory, are its session's, which only a
    // credential names: a
    // session's own token is stamped here whatever its params say, and only
    // the hub's own connections (a facade that checked the token itself) may
    // name another's.
    if matches!(
        method,
        "tickets.propose"
            | "tickets.ownProposals"
            | "tickets.withdrawProposal"
            | "browser.open"
            | "browser.snapshot"
            | "browser.act"
            | "browser.screenshot"
            | "browser.logs"
            | "browser.evaluate"
            | "browser.close"
            | "boards.addImage"
            | "boards.publish"
            | "boards.read"
            | "memory.note"
            | "memory.recall"
            | "memory.forget"
            | "memory.list"
    ) {
        if params.is_null() {
            params = json!({});
        }
        let own = identity.session();
        if let Some(map) = params.as_object_mut()
            && (own.is_some() || !identity.may_assert_session())
        {
            map.retain(|key, _| !key.eq_ignore_ascii_case("callerSessionId"));
            if let Some(own) = own {
                map.insert("callerSessionId".into(), json!(own));
            }
        }
        return Ok(params);
    }
    // Progress goes to the reporting session's parent: only an identity
    // that may assert a session names it. An operator credential (a paired
    // device, a Peer hub's link) reports as no one's worker.
    if method == "fleet.reportProgress" && !identity.may_assert_session() {
        if let Some(map) = params.as_object_mut() {
            map.retain(|key, _| !key.eq_ignore_ascii_case("callerSessionId"));
        }
        return Ok(params);
    }
    // A pre-warm resolves exactly what the launch.spawn that adopts it
    // will: the same params, rewritten the same way.
    if !matches!(
        method,
        "launch.spawn" | "launch.prewarm" | "agents.dispatchPrepare"
    ) {
        return Ok(params);
    }
    let Some(map) = params.as_object_mut() else {
        return Ok(params);
    };
    let mut folded = BTreeMap::new();
    for key in map.keys() {
        let lower = lower_key(key);
        if let Some(previous) = folded.insert(lower, key) {
            bail!("launch.spawn: params carry {previous:?} and {key:?}, which differ only by case");
        }
    }
    for key in map.keys() {
        let lower = lower_key(key);
        if let Some(canonical) = spawn_keys()
            .iter()
            .find(|known| known.eq_ignore_ascii_case(&lower))
            && key != canonical
        {
            bail!("launch.spawn: non-canonical param {key:?}; use {canonical:?}");
        }
    }
    map.remove("launchIntegrationGranted");
    if let Some(selected) = map.get("launchIntegrationId").filter(|v| !v.is_null()) {
        let id = selected
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 200 && s.trim() == *s)
            .ok_or_else(|| anyhow!("invalid launch integration selection"))?;
        let _ = id;
        if !identity.authenticated_host() {
            bail!("launch integrations require the server owner");
        }
        map.insert("launchIntegrationGranted".into(), json!(true));
    }
    if !identity.may_assert_session() {
        map.remove("dispatchOwnerSessionId");
        map.remove("retrySourceSessionId");
    }
    if !identity.federated {
        map.remove("remoteOrigin");
    } else if let Some(origin) = map.get_mut("remoteOrigin") {
        let origin = origin
            .as_object_mut()
            .ok_or_else(|| anyhow!("invalid remote origin"))?;
        origin.retain(|key, _| !key.eq_ignore_ascii_case("ownerKey"));
        origin.insert("ownerKey".into(), json!(identity.token_id));
    }
    for key in ["profileGranted", "yoloGranted", "escalationScrubbed"] {
        map.remove(key);
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Kind, Record};
    fn scoped(scope: &str, facade: bool) -> Identity {
        Identity {
            kind: Kind::Scoped(Record {
                scope: scope.into(),
                facade_authority: facade,
                ..Default::default()
            }),
            token_id: "verified".into(),
            federated: false,
        }
    }
    #[test]
    fn spawn_identity_stamps_cannot_be_supplied_by_a_scoped_operator() {
        let caller = scoped("operator", false);
        let p=sanitize(&caller,"launch.spawn",json!({"remoteOrigin":{"ownerKey":"forged"},"dispatchOwnerSessionId":"someone","retrySourceSessionId":"another","profileGranted":true,"yoloGranted":true,"escalationScrubbed":["fake"],"model":"opus"})).unwrap();
        assert_eq!(p, json!({"model":"opus"}));
        assert!(
            sanitize(
                &caller,
                "launch.spawn",
                json!({"launchIntegrationId":"plugin"})
            )
            .is_err()
        );
        for key in [
            "Model",
            "ProfileGranted",
            "RemoteOrigin",
            "LaunchIntegrationGranted",
        ] {
            assert!(sanitize(&caller, "launch.spawn", json!({key:true})).is_err());
        }
        assert!(sanitize(&caller, "launch.spawn", json!({"unknown":1,"UNKNOWN":2})).is_err());
    }
    #[test]
    fn canonical_spawn_keys_use_reference_simple_unicode_lowercase() {
        let identity = Identity::host("fixture");
        for method in ["launch.spawn", "agents.dispatchPrepare"] {
            assert!(spawn_keys().len() >= 46);
            for key in spawn_keys() {
                let alias = key.to_ascii_uppercase();
                assert_ne!(&alias, key);
                assert!(
                    sanitize(&identity, method, json!({alias: null})).is_err(),
                    "{method}: {key}"
                );
                assert!(
                    sanitize(&identity, method, json!({key: null})).is_ok(),
                    "canonical {method}: {key}"
                );
            }
            for params in [
                Value::Null,
                json!([]),
                json!(7),
                json!("provider-owned scalar"),
            ] {
                assert_eq!(sanitize(&identity, method, params.clone()).unwrap(), params);
            }
            for key in ["tasKId", "profileİd", "TASKID"] {
                assert!(
                    sanitize(&identity, method, json!({key:"value"})).is_err(),
                    "{method}: {key}"
                );
            }
            for params in [
                json!({"ΟΣ":1,"οσ":2}),
                json!({"İ":1,"i":2}),
                json!({"K":1,"k":2}),
            ] {
                assert!(sanitize(&identity, method, params).is_err(), "{method}");
            }
            let unknown = json!({"singleUnknown":"preserved", "taskId":"task"});
            assert_eq!(
                sanitize(&identity, method, unknown.clone()).unwrap(),
                unknown
            );
        }
        assert_eq!(lower_key("ΟΣ"), "οσ");
        assert_eq!(lower_key("İ"), "i");
    }

    #[test]
    fn only_local_host_or_provisioned_facade_can_assert_local_session_lineage() {
        let raw = json!({"dispatchOwnerSessionId":"parent"});
        assert_eq!(
            sanitize(&Identity::host("host"), "launch.spawn", raw.clone()).unwrap(),
            raw
        );
        assert_eq!(
            sanitize(&scoped("operator", true), "launch.spawn", raw.clone()).unwrap(),
            raw
        );
        assert_eq!(
            sanitize(&scoped("provider", true), "launch.spawn", raw.clone()).unwrap(),
            json!({})
        );
        let mut peer = Identity::host("peer");
        peer.federated = true;
        let p=sanitize(&peer,"launch.spawn",json!({"remoteOrigin":{"ownerkey":"forged","dispatchId":"id"},"dispatchOwnerSessionId":"parent"})).unwrap();
        assert_eq!(p["remoteOrigin"]["ownerKey"], peer.token_id);
        assert!(p.get("dispatchOwnerSessionId").is_none());
        assert!(p["remoteOrigin"].get("ownerkey").is_none());
    }
    #[test]
    fn only_a_session_asserting_identity_names_the_lookout_or_an_agent_sender() {
        let claim = json!({"callerSessionId":"lookout-1","CallerSessionID":"x","text":"t"});
        let kept = json!({"callerSessionId":"lookout-1","CallerSessionID":"x","text":"t"});
        let mut peer = Identity::host("peer");
        peer.federated = true;
        for method in [
            "lookout.note",
            "lookout.tell",
            "lookout.triage",
            "lookout.catchUp",
            "lookout.resume",
            "lookout.askFork",
            "lookout.react",
            "lookout.skills",
            "lookout.skillWrite",
            "lookout.skillRemove",
            "lookout.jobWrite",
            "lookout.jobRemove",
            "sessions.sendMessage",
        ] {
            // The hub's own connection and the facade's delegated one keep it.
            assert_eq!(
                sanitize(&Identity::host("host"), method, claim.clone()).unwrap(),
                kept,
                "{method}"
            );
            assert_eq!(
                sanitize(&scoped("operator", true), method, claim.clone()).unwrap(),
                kept,
                "{method}"
            );
            // A trusted operator credential (a paired device, a minted
            // token), a lower tier and a Peer lose it.
            for identity in [
                scoped("operator", false),
                scoped("triage", false),
                peer.clone(),
            ] {
                assert_eq!(
                    sanitize(&identity, method, claim.clone()).unwrap(),
                    json!({"text":"t"}),
                    "{method}"
                );
            }
        }
    }
    #[test]
    fn a_ticket_proposal_is_stamped_with_its_tokens_session() {
        let forged = json!({"callerSessionId":"other","CallerSessionID":"x","id":"p"});
        let named = |label: &str, facade: bool| {
            let mut identity = scoped("operator", facade);
            if let Kind::Scoped(record) = &mut identity.kind {
                record.label = label.into();
            }
            identity
        };
        for method in [
            "tickets.propose",
            "tickets.ownProposals",
            "tickets.withdrawProposal",
            "browser.open",
            "browser.evaluate",
            "browser.close",
            "boards.addImage",
            "boards.publish",
            "boards.read",
            "memory.note",
            "memory.recall",
            "memory.forget",
            "memory.list",
        ] {
            for facade in [false, true] {
                let own = named("session:worker", facade);
                assert_eq!(
                    sanitize(&own, method, forged.clone()).unwrap(),
                    json!({"callerSessionId":"worker","id":"p"}),
                    "{method}"
                );
                assert_eq!(
                    sanitize(&own, method, Value::Null).unwrap(),
                    json!({"callerSessionId":"worker"})
                );
            }
            // A device, a Peer (even presenting a session's token): no one's.
            let mut peer = named("session:worker", false);
            peer.federated = true;
            for identity in [named("Remote Control: phone", false), peer] {
                assert_eq!(
                    sanitize(&identity, method, forged.clone()).unwrap(),
                    json!({"id":"p"}),
                    "{method}"
                );
            }
            assert_eq!(
                sanitize(&Identity::host("host"), method, forged.clone()).unwrap(),
                forged
            );
        }
    }
    #[test]
    fn progress_and_replay_use_verified_identity() {
        assert_eq!(sanitize(&scoped("view",false),"fleet.reportProgress",json!({"callerSessionId":"forged","CallerSessionId":"also-forged","text":"progress"})).unwrap(),json!({"text":"progress"}));
        // An operator credential (a paired device, a hand-minted token) and
        // a Peer hub, even on the host credential, report as no session; the
        // hub's own connections and the facade's delegated one keep theirs.
        let mut peer = Identity::host("t");
        peer.federated = true;
        for identity in [scoped("operator", false), scoped("triage", false), peer] {
            assert_eq!(
                sanitize(
                    &identity,
                    "fleet.reportProgress",
                    json!({"callerSessionId":"worker","CallerSessionId":"worker","note":"n"})
                )
                .unwrap(),
                json!({"note":"n"})
            );
        }
        for identity in [Identity::host("t"), scoped("operator", true)] {
            assert_eq!(
                sanitize(
                    &identity,
                    "fleet.reportProgress",
                    json!({"callerSessionId":"worker","note":"n"})
                )
                .unwrap(),
                json!({"callerSessionId":"worker","note":"n"})
            );
        }
        assert_eq!(
            sanitize(
                &scoped("operator", false),
                "agents.dispatchReplay",
                json!({"OriginKey":"forged","dispatchId":"one"})
            )
            .unwrap(),
            json!({"originKey":"verified","dispatchId":"one"})
        );
    }
}
