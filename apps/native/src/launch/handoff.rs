//! "Continue with…": hand a session's work, running or stopped, to a new agent
//! of another provider, or "Start fresh from a summary" with a new agent of the
//! same one. A session on a linked machine goes on on that machine.
//! The owning hub writes a brief (`launch.handoffAgentBrief`, the source
//! agent's own, with its mechanical fallback; `launch.handoffSummaryBrief`, a
//! cheap model's summary, with the same fallback; or `launch.handoffBrief`,
//! the mechanical digest) and the successor starts through the ordinary
//! `launch.spawn` path in the source's exact folder. The takeover message is
//! staged in the successor's composer for review, never sent for the user.
//!
//! Only the agent tier touches the source (it takes one turn). The summary
//! tier exists for a session whose prompt cache has gone cold: resuming it
//! just to describe itself would re-read its whole context at full price.
//!
//! A handoff is a new agent reading a file: it does not move the provider
//! session, its private context or a Fleet Manager's role, and it never stops
//! or rewrites the source.
use crate::kernel::methods;
use crate::kernel::{CodexAccess, Provider, SessionId};
use anyhow::{Result, bail, ensure};
use serde_json::Value;

use crate::{
    controller::NewSession,
    launch::{LaunchProvider, Permission},
    sessions::session::Session,
};

/// Who writes the brief.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Brief {
    /// The source agent writes it (takes one turn); the hub falls back to the
    /// mechanical digest when it cannot or does not within its deadline.
    #[default]
    Agent,
    /// A cheap model (the hub's title harness, Haiku for Claude) summarizes
    /// the deterministic digest and the conversation's tail. Nothing is sent
    /// to the source; the hub falls back to the mechanical digest on failure.
    Summary,
    /// The hub's deterministic digest of the retained conversation.
    Mechanical,
}

impl Brief {
    pub fn method(self) -> &'static str {
        match self {
            Self::Agent => methods::LAUNCH_HANDOFF_AGENT_BRIEF,
            Self::Summary => methods::LAUNCH_HANDOFF_SUMMARY_BRIEF,
            Self::Mechanical => methods::LAUNCH_HANDOFF_BRIEF,
        }
    }

    /// Who writes it, for a fallback notice.
    fn author(self) -> &'static str {
        match self {
            Self::Agent => "The source agent",
            Self::Summary => "The summary model",
            Self::Mechanical => "The hub",
        }
    }
}

/// The provider a session continues with unless another is picked, or why it
/// cannot: Codex after Claude, Claude after any other.
pub fn target(session: &Session) -> Result<Provider> {
    if session.wake_target {
        bail!(
            "Fleet Manager sessions are replaced through manager replacement, which moves their \
             workers and journal. An ordinary handoff would not, so it is not offered here."
        );
    }
    let target = match session.provider {
        Provider::Claude => Provider::Codex,
        _ => Provider::Claude,
    };
    ensure!(
        crate::launch::absolute_directory(session.cwd.as_str()),
        "This session has no project folder to continue in."
    );
    Ok(target)
}

/// The session's own agent as one to "Start fresh from a summary" (a new one
/// with an empty context, for a session too long or too cold to resume
/// cheaply): its provider, and its id when it is a custom agent. `None` where
/// the session cannot be handed off, or native launches do not start it.
pub fn own(session: &Session) -> Option<(Provider, String)> {
    target(session).ok()?;
    let agent = match session.provider {
        Provider::Acp => session.acp_agent.trim(),
        _ => "",
    };
    (session.provider.launchable() || !agent.is_empty())
        .then(|| (session.provider.clone(), agent.to_owned()))
}

/// The session's own provider, as a launch target (Claude for one native
/// launches do not start).
pub fn same(session: &Session) -> Provider {
    match session.provider {
        Provider::Codex | Provider::Antigravity => session.provider.clone(),
        _ => Provider::Claude,
    }
}

/// The provider a resume of `session` runs: its own, ACP agents included
/// (the hub relaunches the agent the session recorded).
pub fn resume_provider(session: &Session) -> Provider {
    match session.provider {
        Provider::Acp => Provider::Acp,
        _ => same(session),
    }
}

/// The mode a successor inherits from: Codex plan mode lives beside its
/// approvals (`collaborationMode`, never `livePermissionMode`), so a Codex
/// session in plan mode hands over "plan"; otherwise the CLI's observed mode,
/// else its live or requested one.
pub fn source_mode(session: &Session) -> &str {
    if session.in_plan_mode() {
        "plan"
    } else {
        session.access_mode()
    }
}

/// The sandboxed level a Codex session runs at: nothing that goes on from it
/// in Codex may have more. A level nobody here knows is the least one.
pub fn sandboxed(session: &Session) -> Option<CodexAccess> {
    (session.provider == Provider::Codex)
        .then(|| CodexAccess::read(session.access_mode().trim()))
        .filter(|level| level.is_sandboxed())
}

/// The access a successor of `source` starts with on `target`: a sandboxed
/// Codex session's own level in Codex, asking anywhere else.
pub fn carried_access(source: &Session, target: &Provider) -> Permission {
    match sandboxed(source) {
        Some(level) if *target == Provider::Codex => level.into(),
        // Its plan mode has a twin there, which changes nothing either.
        _ => carry_permission(target, source_mode(source)),
    }
}

/// Carry the source's access to the successor without ever widening it.
/// Bypass in either vocabulary stays full access (the same intent); a mode
/// the target does not offer, an unknown or live-only mode, or no report at
/// all falls back to asking.
pub fn carry_permission(target: &Provider, source_mode: &str) -> Permission {
    let carried = match source_mode.trim() {
        "bypassPermissions" | "yolo" => Permission::FullAccess,
        "acceptEdits" | "accept-edits" => Permission::AcceptEdits,
        "auto" => Permission::Auto,
        "plan" => Permission::Plan,
        _ => Permission::Ask,
    };
    if Permission::choices(target).contains(&carried) {
        carried
    } else {
        Permission::Ask
    }
}

/// How every takeover message begins: what a client recognizes to show a
/// provider switch's message as the divider instead.
pub use workspacer_kernel::TAKEOVER_LEAD;

/// The takeover message staged in the successor's composer. Keeps the
/// desktop's wording (and its `handoff brief at ` phrase) so every client
/// hands off the same way.
pub fn successor_prompt(path: &str) -> String {
    format!(
        "{TAKEOVER_LEAD} \
         First read the handoff brief at {path}, then continue the work from where it left off — \
         don't start over or redo completed steps. Reply with a one-paragraph summary of the \
         state and your next step."
    )
}

/// A brief the hub reported as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    /// On the hub's machine; the successor runs there too.
    pub path: String,
    /// Why the requested brief was replaced by the mechanical digest.
    pub fallback: Option<String>,
    /// The brief that was asked for.
    pub kind: Brief,
    /// The source's agent was still at work and was ended before this was
    /// written (a provider switch).
    pub source_ended: bool,
}

/// Read a brief reply. Anything short of `ok` with a path is a failure:
/// a successor is never started without a brief to read.
pub fn written(reply: &Value, kind: Brief) -> Result<Written> {
    if reply["ok"] == false {
        bail!(
            "{}",
            reply["error"]
                .as_str()
                .filter(|e| !e.is_empty())
                .unwrap_or("The hub could not write the handoff brief")
        );
    }
    let Some(path) = reply["path"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        bail!("The hub wrote no handoff brief file");
    };
    ensure!(
        crate::launch::absolute_directory(path) && !path.contains('\n'),
        "The hub returned an unusable brief path"
    );
    Ok(Written {
        path: path.to_owned(),
        fallback: (reply["fallback"] == true).then(|| {
            reply["error"]
                .as_str()
                .filter(|e| !e.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{} did not write the brief", kind.author()))
        }),
        kind,
        source_ended: reply["sourceEnded"] == true,
    })
}

/// One requested handoff: the source and the successor's launch settings.
#[derive(Clone, Debug)]
pub struct Request {
    pub source: SessionId,
    pub brief: Brief,
    pub successor: NewSession,
    /// A provider switch inside one conversation (the model menu): the
    /// successor `continuesFrom` the source, its takeover message is sent
    /// rather than staged, and the source's agent is ended: before the
    /// successor starts when it is still at work, else once it has started.
    pub switch: bool,
}

/// Whether the source's account is out of usage: it can neither write its own
/// brief nor pay for a summary, so its work goes on at once from the hub's.
pub fn limited(source: &Session, now: i64) -> bool {
    use crate::kernel::turn::TurnOutcome;
    if source.limits.exhausted(now).is_some() {
        return true;
    }
    // Idle since the limit reset: nothing has said so but the clock.
    let resets = [
        source.limits.five_hour_resets_at,
        source.limits.seven_day_resets_at,
    ];
    let cut_short = |turn: &crate::kernel::turn::TurnEnd| {
        turn.outcome == TurnOutcome::Limit
            && !resets
                .iter()
                .flatten()
                .any(|at| *at <= now && at * 1000 > turn.at)
    };
    !source.working() && source.last_turn.as_ref().is_some_and(cut_short)
}

/// The request a model menu's pick on the other provider makes: the
/// session goes on in `successor`'s provider from the hub's digest of its
/// conversation (instant, no model call), with its access carried over.
pub fn switch(source: &Session, mut successor: NewSession) -> Request {
    successor.cwd = source.cwd.to_string();
    successor.label = source.label.trim().to_owned();
    successor.permission = carried_access(source, &successor.provider);
    successor.continues_from = Some(source.id.to_string());
    Request {
        source: source.id.clone(),
        brief: Brief::Mechanical,
        successor,
        switch: true,
    }
}

impl Request {
    /// Check the request against the source as the controller knows it.
    /// The successor must start in the source's exact folder (or its
    /// project, for one whose worktree is gone), on the provider
    /// it continues with, and with no message sent on the user's behalf.
    pub fn validate(&self, source: &Session) -> Result<()> {
        target(source)?;
        ensure!(
            self.successor.cwd == source.cwd
                || !source.project_cwd.is_empty() && self.successor.cwd == source.project_cwd,
            "The new session must start in the same folder as this one, or in its project"
        );
        // The hub holds it to that too; an older one would not.
        if let (Provider::Codex, Some(level)) = (&self.successor.provider, sandboxed(source)) {
            ensure!(
                self.successor
                    .permission
                    .sandboxed()
                    .is_some_and(|asked| asked <= level),
                "This session is {}; the new one cannot have more access",
                Permission::from(level).label().to_lowercase()
            );
        }
        ensure!(
            self.successor.message.trim().is_empty() && self.successor.resume_session_id.is_none(),
            "A handoff starts a fresh session and stages its first message for review"
        );
        if self.switch {
            ensure!(
                self.successor.provider != source.provider,
                "This session runs {} already",
                source.provider.label()
            );
            ensure!(
                self.successor.continues_from.as_deref() == Some(source.id.as_str()),
                "A switched session must continue this one"
            );
        } else {
            ensure!(
                self.successor.continues_from.is_none(),
                "Only a provider switch continues the same conversation"
            );
        }
        ensure!(
            self.brief != Brief::Agent || !source.stopped(),
            "An ended session's agent cannot write its own brief; use a summary"
        );
        self.successor.params().map(|_| ())
    }
}

/// Where a handoff is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Brief(Brief),
    Starting,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub number: u64,
    pub source: SessionId,
    pub provider: Provider,
    pub stage: Stage,
}

/// A finished handoff, successful or not, for the window that asked.
#[derive(Clone, Debug)]
pub struct HandoffReceipt {
    pub number: u64,
    pub source: SessionId,
    pub provider: Provider,
    pub successor: Option<SessionId>,
    pub brief: Option<Written>,
    pub error: Option<String>,
    /// A provider switch: the conversation goes on in `successor`, and its
    /// unsent text with it.
    pub switched: bool,
}

impl HandoffReceipt {
    /// What the user is told: honest about a fallback brief and about a
    /// brief left behind when the successor could not start.
    pub fn summary(&self) -> String {
        let name = self.provider.label();
        let fallback = self
            .brief
            .as_ref()
            .and_then(|b| Some((b.kind, b.fallback.as_ref()?)))
            .map(|(kind, why)| {
                format!(
                    " {} did not write the brief ({}), so the hub's mechanical summary of its \
                     conversation was used instead.",
                    kind.author(),
                    why.trim_end_matches('.')
                )
            })
            .unwrap_or_default();
        // The lead says which kind of success it was; the window's notice
        // tone keys on it (a fallback brief stays a warning).
        let lead = if fallback.is_empty() {
            "Handoff ready"
        } else {
            "Handoff ready with a fallback brief"
        };
        match (&self.successor, &self.error) {
            (Some(_), _) => format!(
                "{lead}: {name} started in the same folder. Review the handoff message in the \
                 composer, then send it. The original session stays available with its \
                 history.{fallback}"
            ),
            (None, Some(error)) => match &self.brief {
                Some(brief) => format!(
                    "The brief was written to {}, but {name} could not be started: {error}{}{}",
                    brief.path,
                    if brief.source_ended {
                        " The original agent was stopped first; send it a message to continue there."
                    } else {
                        ""
                    },
                    if crate::launch::uncertain_outcome(error) {
                        " Check your sessions before trying again."
                    } else {
                        ""
                    }
                ),
                None => format!("Could not prepare the handoff brief: {error}"),
            },
            (None, None) => format!("{name} was not started."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A source session; `""` is a row that never named its provider.
    fn session(provider: &str) -> Session {
        let mut session = Session {
            id: "src".into(),
            cwd: "/work/repo-wt".into(),
            mode: Some("idle".into()),
            ..Default::default()
        };
        session.merge(&json!({"provider": provider}));
        session
    }

    /// A switch goes to another provider, continues its source, keeps its
    /// folder and name, and reads the hub's digest; a plain handoff never
    /// claims to continue the same conversation.
    #[test]
    fn a_switch_continues_its_source_on_the_other_provider() {
        let mut source = session("claude");
        source.label = "Fix login".into();
        let switch = super::switch(
            &source,
            NewSession {
                provider: Provider::Codex,
                cwd: "/elsewhere".into(),
                ..Default::default()
            },
        );
        assert!(switch.switch);
        assert_eq!(switch.brief, Brief::Mechanical);
        assert_eq!(switch.successor.cwd, "/work/repo-wt");
        assert_eq!(switch.successor.label, "Fix login");
        assert_eq!(switch.successor.continues_from.as_deref(), Some("src"));
        switch.validate(&source).unwrap();
        assert_eq!(switch.successor.params().unwrap()["continuesFrom"], "src");
        let same = super::switch(
            &source,
            NewSession {
                provider: Provider::Claude,
                ..Default::default()
            },
        );
        assert!(same.validate(&source).is_err(), "a switch changes provider");
        let mut plain = request(&source, "codex");
        plain.successor.continues_from = Some("src".into());
        assert!(plain.validate(&source).is_err());
    }

    fn request(source: &Session, provider: &str) -> Request {
        Request {
            source: source.id.clone(),
            brief: Brief::Agent,
            successor: NewSession {
                provider: provider.into(),
                cwd: source.cwd.to_string(),
                ..Default::default()
            },
            switch: false,
        }
    }

    #[test]
    fn every_provider_continues_with_another_and_managers_are_gated() {
        assert_eq!(target(&session("claude")).unwrap(), "codex");
        assert_eq!(target(&session("")).unwrap(), "codex");
        for provider in ["codex", "antigravity", "copilot", "opencode", "pi", "acp"] {
            let mut source = session(provider);
            source.mode = Some("stopped".into());
            assert_eq!(target(&source).unwrap(), "claude", "{provider}");
            let mut handoff = request(&source, "claude");
            handoff.brief = Brief::Summary;
            handoff.validate(&source).unwrap();
        }
        let mut manager = session("claude");
        manager.wake_target = true;
        assert!(
            target(&manager)
                .unwrap_err()
                .to_string()
                .contains("manager replacement")
        );
        let mut folderless = session("codex");
        folderless.cwd = "relative".into();
        assert!(target(&folderless).is_err());
    }

    #[test]
    fn manager_flag_is_read_from_snapshots() {
        let mut s = Session::default();
        s.merge(&json!({"sessionId":"m","isWakeTarget":true,"settings":{"permissionMode":"plan"}}));
        assert!(s.wake_target);
        assert_eq!(s.permission_mode, "plan");
        s.merge(&json!({"livePermissionMode":"bypassPermissions"}));
        assert_eq!(s.permission_mode, "bypassPermissions");
        // A later delta without the flag keeps it.
        s.merge(&json!({"mode":"idle"}));
        assert!(s.wake_target);
    }

    #[test]
    fn access_is_carried_and_never_widened() {
        assert_eq!(
            carry_permission(&Provider::Codex, "bypassPermissions"),
            Permission::FullAccess
        );
        assert_eq!(
            carry_permission(&Provider::Claude, "yolo"),
            Permission::FullAccess
        );
        assert_eq!(
            carry_permission(&Provider::Codex, "acceptEdits"),
            Permission::Ask
        );
        assert_eq!(carry_permission(&Provider::Codex, "plan"), Permission::Ask);
        assert_eq!(
            carry_permission(&Provider::Claude, "plan"),
            Permission::Plan
        );
        assert_eq!(carry_permission(&Provider::Claude, "ask"), Permission::Ask);
        assert_eq!(carry_permission(&Provider::Claude, ""), Permission::Ask);
        assert_eq!(
            carry_permission(&Provider::Claude, "dontAsk"),
            Permission::Ask
        );
        assert_eq!(
            carry_permission(&Provider::Claude, "auto"),
            Permission::Auto
        );
        assert_eq!(carry_permission(&Provider::Codex, "auto"), Permission::Ask);
        // Codex plan mode is its collaboration mode, beside ask/yolo.
        let mut codex = Session::default();
        codex.merge(
            &json!({"sessionId":"c","provider":"codex","compacting":false,
            "livePermissionMode":"ask","collaborationMode":"plan"}),
        );
        assert_eq!(source_mode(&codex), "plan");
        assert_eq!(
            carry_permission(&Provider::Claude, source_mode(&codex)),
            Permission::Plan
        );
        codex.merge(&json!({"collaborationMode":"default"}));
        assert_eq!(source_mode(&codex), "ask");
    }

    #[test]
    fn a_sandboxed_codex_session_never_widens_in_codex_and_asks_elsewhere() {
        let codex = |mode: &str, collaboration: &str| {
            let mut s = session("codex");
            s.merge(&json!({"livePermissionMode":mode,"compacting":false,
                "collaborationMode":collaboration}));
            s
        };
        for (mode, kept) in [
            ("read-only", Permission::ReadOnly),
            ("workspace", Permission::Workspace),
            // From a newer release: the least access.
            ("network", Permission::ReadOnly),
        ] {
            // Plan mode rides beside the level and does not replace it.
            for collaboration in ["default", "plan"] {
                let source = codex(mode, collaboration);
                assert_eq!(carried_access(&source, &Provider::Codex), kept);
                let mut request = request(&source, "codex");
                for wider in [Permission::Ask, Permission::FullAccess] {
                    request.successor.permission = wider;
                    assert!(request.validate(&source).is_err());
                }
                request.successor.permission = kept;
                request.validate(&source).unwrap();
                request.successor.permission = Permission::ReadOnly;
                request.validate(&source).unwrap();
            }
            let source = codex(mode, "default");
            for target in [Provider::Claude, Provider::Antigravity] {
                assert_eq!(carried_access(&source, &target), Permission::Ask);
            }
        }
        // The other levels hand over as before, and any may be chosen.
        assert_eq!(
            carried_access(&codex("yolo", "default"), &Provider::Claude),
            Permission::FullAccess
        );
        let ask = codex("ask", "default");
        assert_eq!(carried_access(&ask, &Provider::Codex), Permission::Ask);
        let mut wider = request(&ask, "codex");
        wider.successor.permission = Permission::FullAccess;
        wider.validate(&ask).unwrap();
    }

    #[test]
    fn brief_replies_are_success_only_with_an_absolute_path() {
        let written = |reply: Value| super::written(&reply, Brief::Agent);
        let ok = written(json!({"ok":true,"path":"/h/.workspacer/handoffs/a.md"})).unwrap();
        assert_eq!(ok.path, "/h/.workspacer/handoffs/a.md");
        assert_eq!(ok.fallback, None);
        assert_eq!(ok.kind, Brief::Agent);
        let fell = written(json!({"ok":true,"path":"/h/b.md","fallback":true,
            "error":"Source agent did not write the brief before the deadline"}))
        .unwrap();
        assert!(fell.fallback.unwrap().contains("deadline"));
        assert!(written(json!({"ok":false,"error":"mechanical fallback also failed"})).is_err());
        assert!(written(json!({"ok":true,"path":null})).is_err());
        assert!(written(json!({"ok":true,"path":""})).is_err());
        assert!(written(json!({"ok":true,"path":"relative.md"})).is_err());
        // Hub fallback that produced no file reports ok:false with a reason.
        let err = written(json!({"ok":false,"path":null,"fallback":true,"error":"x"})).unwrap_err();
        assert_eq!(err.to_string(), "x");
        // A reasonless fallback names who did not write it.
        let summary = super::written(
            &json!({"ok":true,"path":"/h/c.md","fallback":true}),
            Brief::Summary,
        )
        .unwrap();
        assert_eq!(
            summary.fallback.as_deref(),
            Some("The summary model did not write the brief")
        );
    }

    #[test]
    fn requests_stay_in_the_source_folder_and_send_nothing() {
        let source = session("claude");
        assert!(request(&source, "codex").validate(&source).is_ok());
        // Starting fresh keeps the provider; one native launches do not
        // start is not admitted.
        assert!(request(&source, "claude").validate(&source).is_ok());
        assert!(request(&source, "opencode").validate(&source).is_err());
        let mut custom = request(&source, "acp");
        assert!(custom.validate(&source).is_err(), "it names no agent");
        custom.successor.acp_agent = "gem".into();
        custom.validate(&source).unwrap();
        let mut moved = request(&source, "codex");
        moved.successor.cwd = "/work/repo".into();
        assert!(moved.validate(&source).is_err());
        let mut sent = request(&source, "codex");
        sent.successor.message = "go".into();
        assert!(sent.validate(&source).is_err());
        let mut stopped = source.clone();
        stopped.mode = Some("stopped".into());
        assert!(request(&stopped, "codex").validate(&stopped).is_err());
        let mut quick = request(&stopped, "codex");
        quick.brief = Brief::Mechanical;
        assert!(quick.validate(&stopped).is_ok());
        // An ended agent's summary is written without it, in either direction.
        for provider in ["codex", "claude"] {
            let mut summary = request(&stopped, provider);
            summary.brief = Brief::Summary;
            assert!(summary.validate(&stopped).is_ok(), "{provider}");
        }
        let mut fresh_agent = request(&stopped, "claude");
        fresh_agent.brief = Brief::Agent;
        assert!(fresh_agent.validate(&stopped).is_err());
    }

    #[test]
    fn a_session_starts_fresh_with_its_own_agent_where_that_can_be_started() {
        assert_eq!(Brief::Summary.method(), "launch.handoffSummaryBrief");
        assert_eq!(Brief::Mechanical.method(), "launch.handoffBrief");
        assert_eq!(Brief::Agent.method(), "launch.handoffAgentBrief");
        let own = |s: &Session| super::own(s).map(|(p, agent)| (p.to_string(), agent));
        let mut stopped = session("claude");
        stopped.mode = Some("stopped".into());
        for provider in ["claude", "codex", "antigravity"] {
            let named = Some((provider.to_owned(), String::new()));
            assert_eq!(own(&session(provider)), named);
        }
        assert_eq!(own(&session("")), own(&stopped));
        let mut custom = session("acp");
        assert_eq!(own(&custom), None, "which agent it was is not known");
        custom.acp_agent = "gem".into();
        assert_eq!(own(&custom), Some(("acp".to_owned(), "gem".to_owned())));
        assert_eq!(own(&session("opencode")), None);
        let mut manager = stopped.clone();
        manager.wake_target = true;
        assert_eq!(own(&manager), None, "managers are never handed off");
    }

    #[test]
    fn prompt_names_the_brief_and_summaries_are_honest() {
        let prompt = successor_prompt("/h/.workspacer/handoffs/a.md");
        assert!(prompt.contains("handoff brief at /h/.workspacer/handoffs/a.md"));
        // Search does not take it for the user's words.
        assert!(workspacer_kernel::user_request::is_generated(&prompt));
        let brief = Written {
            path: "/h/a.md".into(),
            fallback: Some("Source agent could not accept the brief request".into()),
            kind: Brief::Agent,
            source_ended: false,
        };
        let done = HandoffReceipt {
            number: 1,
            source: "src".into(),
            provider: "codex".into(),
            successor: Some("new".into()),
            brief: Some(brief.clone()),
            error: None,
            switched: false,
        };
        let text = done.summary();
        assert!(text.starts_with("Handoff ready with a fallback brief: Codex started"));
        assert!(text.contains("The source agent did not write the brief"));
        assert!(text.contains("mechanical summary"));
        let summarized = HandoffReceipt {
            brief: Some(Written {
                fallback: Some("The summary model did not answer in time".into()),
                kind: Brief::Summary,
                ..brief.clone()
            }),
            ..done.clone()
        }
        .summary();
        assert!(summarized.starts_with("Handoff ready with a fallback brief"));
        assert!(summarized.contains("The summary model did not write the brief"));
        let clean = HandoffReceipt {
            brief: Some(Written {
                fallback: None,
                ..brief.clone()
            }),
            ..done.clone()
        }
        .summary();
        assert!(clean.starts_with("Handoff ready: Codex started"));
        // An authored brief takes a turn in the source: never claim it is untouched.
        assert!(text.contains("stays available with its history") && !text.contains("unchanged"));
        let orphaned = HandoffReceipt {
            successor: None,
            error: Some("launch admission may have executed".into()),
            ..done.clone()
        };
        let text = orphaned.summary();
        assert!(text.contains("/h/a.md") && text.contains("Check your sessions"));
        let unprepared = HandoffReceipt {
            brief: None,
            successor: None,
            error: Some("hub disconnected".into()),
            ..done
        };
        assert!(unprepared.summary().starts_with("Could not prepare"));
    }
}
