//! Pre-warm: start a paused Claude session's CLI before its next message.
//!
//! The window says which session it wants warm ([`Command::Prewarm`]): the
//! paused Claude stream session open in the conversation, or none. The loop
//! keeps at most one `launch.prewarm` call out at a time and settles the hub
//! to what was asked last: it discards the session it warmed once that is no
//! longer wanted, and warms the wanted one once nothing else is held. A
//! session is warmed once per time it is wanted, so a refusal is not retried
//! until the window wants it again.
//!
//! A resume of the warmed session adopts it at the hub (same parameters, no
//! message): that launch takes it over and nothing is discarded here.
//!
//! [`Command::Prewarm`]: crate::controller::Command::Prewarm

use serde_json::{Value, json};

use crate::controller::{Completion, ControllerLoop};
use crate::kernel::{SessionId, methods};
use crate::launch::new_session::NewSession;

/// What the loop knows of the pre-warm it asked the hub for.
#[derive(Default)]
pub(crate) struct Prewarm {
    /// The session the window wants warm, with its launch parameters.
    pub(crate) wanted: Option<(SessionId, Value)>,
    /// The session the hub may hold warm for this client.
    pub(crate) held: Option<SessionId>,
    /// The session last asked for while wanted (not asked again).
    pub(crate) tried: Option<SessionId>,
    /// The `launch.prewarm` call out: (its number, session, a discard).
    pub(crate) busy: Option<(u64, SessionId, bool)>,
    pub(crate) number: u64,
}

/// The parameters `launch.prewarm` takes for `request`: the resume's own
/// spawn parameters with no message, so the launch that follows with its
/// message matches them.
pub fn prewarm_params(request: &NewSession) -> anyhow::Result<(SessionId, Value)> {
    let id = request
        .resume_session_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Only a resume can be pre-warmed"))?;
    let mut request = request.clone();
    request.message.clear();
    Ok((SessionId::from(id), request.params()?))
}

impl ControllerLoop {
    /// The window wants `request`'s session warm, or none.
    pub(crate) fn want_prewarm(&mut self, request: Option<NewSession>) {
        let wanted = request.and_then(|request| prewarm_params(&request).ok());
        let id = wanted.as_ref().map(|(id, _)| id.clone());
        if self.prewarm.wanted.as_ref().map(|(id, _)| id) != id.as_ref() {
            self.prewarm.tried = None;
        }
        self.prewarm.wanted = wanted;
        self.drive_prewarm();
    }

    /// A launch for `id` is on its way: when it resumes the session held
    /// warm, the hub adopts it, so it is no longer this client's to discard.
    pub(crate) fn prewarm_launched(&mut self, id: Option<&str>) {
        let Some(id) = id else { return };
        if self
            .prewarm
            .held
            .as_ref()
            .is_some_and(|held| held.as_str() == id)
        {
            self.prewarm.held = None;
        }
        if self
            .prewarm
            .wanted
            .as_ref()
            .is_some_and(|(wanted, _)| wanted.as_str() == id)
        {
            self.prewarm.wanted = None;
            self.prewarm.tried = None;
        }
        // An answer still out for it no longer holds it either.
        self.prewarm.number += 1;
    }

    /// Ask the hub for what is wanted, one call at a time.
    pub(crate) fn drive_prewarm(&mut self) {
        if self.prewarm.busy.is_some() || !self.view.shell.connected {
            return;
        }
        let wanted = self.prewarm.wanted.as_ref().map(|(id, _)| id.clone());
        let call = match (&self.prewarm.held, &wanted) {
            (Some(held), wanted) if wanted.as_ref() != Some(held) => (
                held.clone(),
                json!({"cancel":true,"resumeSessionId":held.as_str()}),
            ),
            (None, Some(id))
                if self.prewarm.tried.as_ref() != Some(id)
                    && !self.view.launch.creating
                    && self.view.may_call(methods::LAUNCH_PREWARM) =>
            {
                self.prewarm.tried = Some(id.clone());
                self.prewarm.held = Some(id.clone());
                let params = self.prewarm.wanted.as_ref().map(|(_, p)| p.clone());
                (id.clone(), params.unwrap_or_default())
            }
            _ => return,
        };
        self.prewarm.number += 1;
        let number = self.prewarm.number;
        let backend = self.backend.clone();
        let (session, params) = call;
        let cancel = params.get("cancel").is_some();
        self.prewarm.busy = Some((number, session.clone(), cancel));
        self.push_in_flight(Box::pin(async move {
            let result = backend.call(methods::LAUNCH_PREWARM, params).await;
            Completion::Prewarm(number, session, cancel, result)
        }));
    }

    /// A `launch.prewarm` call answered.
    pub(crate) fn prewarmed(
        &mut self,
        number: u64,
        session: SessionId,
        cancel: bool,
        result: anyhow::Result<Value>,
    ) {
        self.prewarm.busy = None;
        let warm = matches!(&result, Ok(reply) if reply["prewarmed"] == true);
        match &result {
            Ok(reply) => tracing::info!(
                session = %session,
                cancel,
                reply = %reply,
                "pre-warm answered"
            ),
            Err(error) => tracing::info!(session = %session, cancel, %error, "pre-warm failed"),
        }
        // Still current (no launch adopted it since): a discard always lets
        // it go; a refusal holds nothing. A failed call may have reached the
        // hub, so it is discarded once no longer wanted.
        if self.prewarm.held.as_ref() == Some(&session)
            && (cancel || (number == self.prewarm.number && result.is_ok() && !warm))
        {
            self.prewarm.held = None;
        }
        self.drive_prewarm();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Provider;
    use crate::launch::Permission;
    use crate::wire::backend::Backend;

    fn controller_loop() -> ControllerLoop {
        let config = crate::wire::bus::Config::new("ws://127.0.0.1:9/bus".into(), None).unwrap();
        let mut ctl = ControllerLoop::new(Backend::connect(config).0);
        ctl.view.shell.connected = true;
        ctl
    }

    fn resume(id: &str) -> NewSession {
        NewSession {
            provider: Provider::Claude,
            cwd: "/work".into(),
            permission: Permission::Ask,
            resume_session_id: Some(id.into()),
            ..Default::default()
        }
    }

    /// The call out: (session, a discard).
    fn out(ctl: &ControllerLoop) -> Option<(String, bool)> {
        ctl.prewarm
            .busy
            .as_ref()
            .map(|(_, id, cancel)| (id.to_string(), *cancel))
    }

    fn answer(ctl: &mut ControllerLoop, reply: anyhow::Result<Value>) {
        let (number, session, cancel) = ctl.prewarm.busy.clone().expect("a call is out");
        ctl.prewarmed(number, session, cancel, reply);
    }

    fn warm() -> anyhow::Result<Value> {
        Ok(json!({"prewarmed": true}))
    }

    #[tokio::test]
    async fn one_call_at_a_time_settles_to_what_was_wanted_last() {
        let mut ctl = controller_loop();
        ctl.want_prewarm(Some(resume("a")));
        assert_eq!(out(&ctl), Some(("a".into(), false)));
        let params = &ctl.prewarm.wanted.as_ref().unwrap().1;
        assert_eq!(params["resumeSessionId"], "a");
        assert!(params.get("message").is_none(), "no message: {params}");

        // Switched away, then to b, while a is still starting: nothing more
        // goes out until it answers; then a is discarded, then b warmed.
        ctl.want_prewarm(None);
        ctl.want_prewarm(Some(resume("b")));
        assert_eq!(out(&ctl), Some(("a".into(), false)));
        answer(&mut ctl, warm());
        assert_eq!(out(&ctl), Some(("a".into(), true)), "a is let go first");
        answer(&mut ctl, Ok(json!({"discarded": true})));
        assert_eq!(out(&ctl), Some(("b".into(), false)));
        answer(&mut ctl, warm());
        assert_eq!(out(&ctl), None);
        assert_eq!(ctl.prewarm.held.as_ref().map(|id| id.as_str()), Some("b"));

        // Away and back: discarded, then warmed again.
        ctl.want_prewarm(None);
        assert_eq!(out(&ctl), Some(("b".into(), true)));
        answer(&mut ctl, Err(anyhow::anyhow!("timed out")));
        assert_eq!(ctl.prewarm.held, None, "a discard always lets it go");
        ctl.want_prewarm(Some(resume("b")));
        assert_eq!(out(&ctl), Some(("b".into(), false)));
    }

    #[tokio::test]
    async fn the_resume_that_follows_adopts_it_and_nothing_is_discarded() {
        let mut ctl = controller_loop();
        ctl.want_prewarm(Some(resume("a")));
        answer(&mut ctl, warm());
        ctl.prewarm_launched(Some("a"));
        assert_eq!(ctl.prewarm.held, None);
        ctl.want_prewarm(None);
        assert_eq!(out(&ctl), None, "the launch took it over: no discard");

        // The message lands while the pre-warm is still starting: its
        // answer comes after the launch and changes nothing.
        ctl.want_prewarm(Some(resume("b")));
        ctl.prewarm_launched(Some("b"));
        answer(&mut ctl, warm());
        ctl.want_prewarm(None);
        assert_eq!(out(&ctl), None);
        assert_eq!(ctl.prewarm.held, None);

        // Another session's launch leaves the pre-warm alone.
        ctl.want_prewarm(Some(resume("c")));
        answer(&mut ctl, warm());
        ctl.prewarm_launched(Some("d"));
        assert_eq!(ctl.prewarm.held.as_ref().map(|id| id.as_str()), Some("c"));
    }

    #[tokio::test]
    async fn a_refusal_is_not_asked_again_until_wanted_again() {
        let mut ctl = controller_loop();
        ctl.want_prewarm(Some(resume("a")));
        answer(&mut ctl, Ok(json!({"prewarmed": false, "reason": "off"})));
        assert_eq!(ctl.prewarm.held, None);
        ctl.want_prewarm(Some(resume("a")));
        assert_eq!(out(&ctl), None, "not retried while still wanted");
        ctl.want_prewarm(None);
        assert_eq!(out(&ctl), None, "nothing held, nothing discarded");
        ctl.want_prewarm(Some(resume("a")));
        assert_eq!(out(&ctl), Some(("a".into(), false)));

        // Nothing while a launch is on its way, nor offline.
        let mut ctl = controller_loop();
        ctl.view.launch.creating = true;
        ctl.want_prewarm(Some(resume("a")));
        assert_eq!(out(&ctl), None);
        let mut ctl = controller_loop();
        ctl.view.shell.connected = false;
        ctl.want_prewarm(Some(resume("a")));
        assert_eq!(out(&ctl), None);
        // Nor without a resume.
        let mut ctl = controller_loop();
        ctl.want_prewarm(Some(NewSession {
            resume_session_id: None,
            ..resume("a")
        }));
        assert_eq!(out(&ctl), None);
    }
}
