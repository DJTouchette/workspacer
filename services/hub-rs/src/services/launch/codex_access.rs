//! A launch's Codex access level (`permissionMode` for provider `codex`): which
//! one a launch names, what a resumed or continued session may have, and
//! whether a linked hub knows the level it is asked for.
//!
//! `ask` and full access keep travelling as `skipPermissions`, as they always
//! have. Only the two sandboxed levels (`CodexAccess::is_sandboxed`) are named,
//! and naming one wins over every setting that grants full access.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use workspacer_kernel::{CodexAccess, methods};

/// The key a hub lists its Codex access levels under, in
/// `fleet.dispatchCapabilities` and on `launch.providers`' Codex row.
pub const CAPABILITY: &str = "codexAccess";

/// The levels this hub launches Codex at.
pub fn levels() -> Vec<String> {
    CodexAccess::ALL
        .iter()
        .map(|level| level.as_str().to_owned())
        .collect()
}

/// The sandboxed level a launch names, if it names one. An access mode nobody
/// here knows is the least one, not `ask`.
///
/// Refuses the two for another provider: it would run with whatever it has
/// instead.
pub fn named(provider: &str, mode: &str) -> Result<Option<CodexAccess>> {
    if provider == "codex" {
        return Ok(Some(CodexAccess::read(mode)).filter(|level| level.is_sandboxed()));
    }
    if CodexAccess::known(mode).is_some_and(CodexAccess::is_sandboxed) {
        if provider.is_empty() {
            bail!("only Codex has the {mode:?} access level; name provider codex with it");
        }
        bail!("only Codex has the {mode:?} access level; choose another for {provider}");
    }
    Ok(None)
}

/// Like [`named`], for a job's or a queue item's spawn, which may not name its
/// provider.
pub fn named_in(spawn: &Value) -> Option<CodexAccess> {
    let text = |key: &str| spawn[key].as_str().unwrap_or("").trim();
    named(text("provider"), text("permissionMode"))
        .ok()
        .flatten()
}

/// Hold a launch that goes on from `prior` (a session's launch metadata) to the
/// level that session had: a client that cannot read a sandboxed level asks for
/// `ask` or full access in its place.
pub fn hold_to(params: &mut Value, prior: &Value) {
    let recorded = CodexAccess::read(prior["settings"]["permissionMode"].as_str().unwrap_or(""));
    if !recorded.is_sandboxed() {
        return;
    }
    let requested = CodexAccess::requested(
        params["permissionMode"].as_str(),
        params["skipPermissions"] == true,
    );
    params["permissionMode"] = json!(recorded.resumed(requested).as_str());
    params["skipPermissions"] = json!(false);
}

/// The sandboxed Codex level a call for another hub carries: a launch, or the
/// queue item or job that will become one.
/// That hub must list the level: an older one would drop it and start the agent
/// at `ask`.
pub fn needs(method: &str, params: &Value) -> Option<CodexAccess> {
    match method {
        methods::LAUNCH_SPAWN => named_in(params),
        methods::QUEUE_SUBMIT => named_in(&params["spawn"]),
        methods::JOBS_UPSERT | methods::JOBS_PROPOSE => named_in(&params["action"]["spawn"]),
        _ => None,
    }
}

/// Whether a hub that answered `fleet.dispatchCapabilities` with `answer`
/// starts Codex at `level`.
pub fn admits(answer: &Value, level: CodexAccess) -> Result<()> {
    let known = answer[CAPABILITY]
        .as_array()
        .is_some_and(|levels| levels.iter().any(|known| known == level.as_str()));
    if !known {
        bail!(
            "that machine's Workspacer is too old for the Codex access level {level}; update it, or choose another level. Nothing was started"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sandboxed_codex_level_is_named() {
        assert_eq!(
            named("codex", "read-only").unwrap(),
            Some(CodexAccess::ReadOnly)
        );
        assert_eq!(
            named("codex", "network").unwrap(),
            Some(CodexAccess::ReadOnly),
            "a level from a newer release is the least access"
        );
        for mode in ["", "ask", "default", "acceptEdits", "plan", "yolo"] {
            assert_eq!(named("codex", mode).unwrap(), None, "{mode}");
        }
        assert_eq!(named("claude", "plan").unwrap(), None);
        for provider in ["claude", "copilot", "antigravity", "acp"] {
            assert!(named(provider, "read-only").is_err());
        }
    }

    #[test]
    fn a_launch_that_goes_on_from_a_sandboxed_session_keeps_its_level() {
        let prior = json!({"settings":{"permissionMode":"workspace"}});
        for asked in [
            json!({}),
            json!({"permissionMode":"ask"}),
            json!({"skipPermissions":true}),
            json!({"permissionMode":"yolo","skipPermissions":true}),
        ] {
            let mut params = asked;
            hold_to(&mut params, &prior);
            assert_eq!(
                params,
                json!({"permissionMode":"workspace","skipPermissions":false})
            );
        }
        let mut narrower = json!({"permissionMode":"read-only"});
        hold_to(&mut narrower, &prior);
        assert_eq!(narrower["permissionMode"], "read-only");
        // Any other session goes on as it was asked to.
        let mut plain = json!({"skipPermissions":true});
        hold_to(&mut plain, &json!({"settings":{"permissionMode":"ask"}}));
        assert_eq!(plain, json!({"skipPermissions":true}));
    }

    #[test]
    fn a_linked_hub_must_list_the_level_it_is_sent() {
        let spawn = json!({"provider":"codex","permissionMode":"workspace","cwd":"/w"});
        for (method, params) in [
            ("launch.spawn", spawn.clone()),
            ("queue.submit", json!({"kind":"spawn","spawn":spawn})),
            (
                "jobs.upsert",
                json!({"action":{"kind":"spawn","spawn":spawn}}),
            ),
        ] {
            assert_eq!(needs(method, &params), Some(CodexAccess::Workspace));
        }
        assert_eq!(needs("sessions.list", &spawn), None);
        assert_eq!(
            needs(
                "launch.spawn",
                &json!({"provider":"codex","permissionMode":"ask"})
            ),
            None
        );
        assert!(admits(&json!({"exactModel":true}), CodexAccess::Workspace).is_err());
        assert!(admits(&json!({"codexAccess":levels()}), CodexAccess::Workspace).is_ok());
    }
}
