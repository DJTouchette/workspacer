//! Resume pre-warm, the hub's half (the engine's is claudemon's
//! `providers::claude_stream::warm`).
//!
//! A paused Claude stream session can have its `--resume` CLI started before
//! its next message, so the message does not wait for the CLI to boot. The
//! pre-warm is prepared like a launch (credential, MCP file, skills,
//! instructions) but recorded nowhere: no journal record, no row, no event.
//! The launch that follows adopts it when it asks for exactly the launch
//! that was prepared, reusing its generation; otherwise it is discarded and
//! the launch prepares its own. Discarding stops the engine's CLI, then
//! revokes the credential. What a pre-warm leaves behind is the per-session
//! MCP file rewritten with a credential that is revoked, the same as any
//! launch that ended.
//!
//! One per hub (a new one discards the old), never while a launch holds the
//! lifecycle, and discarded after [`PREWARM_TTL`] if nothing adopts it. It is
//! no registered session, so the engine's idle shutdown never sees it: the
//! TTL is its idle deadline. Once adopted it is an ordinary session, idle
//! shutdown included.
use super::{Lifecycle, Phase, Plan, validate};
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// How long an unadopted pre-warm is kept. Clients discard theirs sooner,
/// when the user looks elsewhere.
pub const PREWARM_TTL: Duration = Duration::from_secs(5 * 60);

pub(super) struct Warm {
    session: String,
    generation: String,
    /// The engine's claim token for it.
    token: String,
    /// The launch request as resolved, before preparation.
    before: Value,
    /// The launch request after preparation.
    prepared: Value,
}

/// The launch request with its first message left out: what a pre-warm and
/// the launch that adopts it must agree on.
fn without_message(request: &Value) -> Value {
    let mut request = request.clone();
    if let Some(map) = request.as_object_mut() {
        map.remove("first_message");
        map.remove("warm");
    }
    request
}

impl Lifecycle {
    /// Start `plan`'s session ahead of its next message. `plan` is a resume
    /// of a paused Claude stream session, with no message. Answers
    /// `{"prewarmed": true}` or `{"prewarmed": false, "reason"}`.
    pub async fn prewarm(self: &Arc<Self>, plan: Plan) -> Result<Value> {
        let service = self.clone();
        tokio::spawn(async move { service.prewarm_owned(plan, PREWARM_TTL).await }).await?
    }

    /// [`Self::prewarm`] with its own TTL.
    #[doc(hidden)]
    pub async fn prewarm_for(self: &Arc<Self>, plan: Plan, ttl: Duration) -> Result<Value> {
        let service = self.clone();
        tokio::spawn(async move { service.prewarm_owned(plan, ttl).await }).await?
    }

    async fn prewarm_owned(self: &Arc<Self>, mut plan: Plan, ttl: Duration) -> Result<Value> {
        let skip = |reason: &str| Ok(json!({"prewarmed": false, "reason": reason}));
        if plan.provider != "claude"
            || plan.endpoint != "/sessions/spawn-managed"
            || plan.request["resume"].as_str() != Some(plan.session_id.as_str())
            || plan.request["fork"] == true
            || plan
                .request
                .get("first_message")
                .is_some_and(|m| !m.is_null())
        {
            return skip("unsupported");
        }
        // Never behind, or ahead of, a launch: one in flight holds this.
        let Ok(_operation) = self.operations.try_lock() else {
            return skip("launch-in-flight");
        };
        if self.closing.load(std::sync::atomic::Ordering::Acquire) {
            return skip("closing");
        }
        validate(&plan)?;
        let session = plan.session_id.clone();
        if self.record(&session).is_some_and(|r| {
            matches!(r.phase, Phase::Preparing | Phase::Running) || r.revocation_pending
        }) {
            return skip("live");
        }
        let inventory = self
            .phase("engine inventory", self.engine.sessions())
            .await?;
        if inventory.as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["session_id"] == json!(session) && row["mode"] != "stopped")
        }) {
            return skip("live");
        }
        let old = self.warm.lock().unwrap().take();
        self.retire_warm(old).await;
        let started = std::time::Instant::now();
        let generation = uuid::Uuid::new_v4().to_string();
        let token = uuid::Uuid::new_v4().to_string();
        let before = without_message(&plan.request);
        let (endpoint, cwd) = (plan.endpoint, plan.request["cwd"].clone());
        let prepared = self
            .phase(
                "prewarm preparation",
                self.preparation.prepare(&mut plan, &generation),
            )
            .await
            .and_then(|()| {
                validate(&plan)?;
                if plan.session_id != session
                    || plan.endpoint != endpoint
                    || plan.request["cwd"] != cwd
                {
                    anyhow::bail!("preparation changed launch identity or destination");
                }
                Ok(())
            });
        if let Err(error) = prepared {
            self.revoke_warm(&session, &generation).await;
            return Err(error);
        }
        let prepared = plan.request.clone();
        plan.request["warm"] = json!(token);
        let answer = self.phase("prewarm", self.engine.prewarm(&plan)).await;
        match answer {
            Ok(answer) if answer["prewarmed"] == true => {}
            Ok(answer) => {
                self.revoke_warm(&session, &generation).await;
                return Ok(
                    json!({"prewarmed": false, "reason": answer["reason"].as_str().unwrap_or("engine")}),
                );
            }
            Err(error) => {
                // The engine may have started it before the answer was lost.
                let _ = self.engine.discard_prewarm(&session).await;
                self.revoke_warm(&session, &generation).await;
                return Err(error);
            }
        }
        *self.warm.lock().unwrap() = Some(Warm {
            session: session.clone(),
            generation: generation.clone(),
            token,
            before,
            prepared,
        });
        tracing::info!(session = %session, provider = "claude", stage = "prewarm_ready",
            elapsed_ms = started.elapsed().as_millis() as u64, "spawn-timing");
        let service = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            if let Some(service) = service.upgrade() {
                let expired = {
                    let mut warm = service.warm.lock().unwrap();
                    if warm.as_ref().is_some_and(|w| w.generation == generation) {
                        warm.take()
                    } else {
                        None
                    }
                };
                service.retire_warm(expired).await;
            }
        });
        Ok(json!({"prewarmed": true}))
    }

    /// Discard the pre-warm (of `session` only, when one is named): the user
    /// looked elsewhere. Returns whether there was one. A launch that has
    /// already taken it is not affected.
    pub async fn discard_prewarm(&self, session: Option<&str>) -> bool {
        let taken = {
            let mut warm = self.warm.lock().unwrap();
            if warm
                .as_ref()
                .is_some_and(|w| session.is_none_or(|s| s == w.session))
            {
                warm.take()
            } else {
                None
            }
        };
        let found = taken.is_some();
        self.retire_warm(taken).await;
        found
    }

    /// The session pre-warmed now, if any.
    pub fn prewarmed(&self) -> Option<String> {
        self.warm
            .lock()
            .unwrap()
            .as_ref()
            .map(|w| w.session.clone())
    }

    /// For a launch of `plan`'s session, holding the lifecycle: the
    /// pre-warm it adopts, when it asks for exactly the launch that was
    /// prepared. A pre-warm of the session that differs is discarded, so its
    /// CLI never runs beside the launch's. A pre-warm of another session is
    /// left alone.
    pub(super) async fn adopt_prewarm(&self, plan: &Plan) -> Option<Warm> {
        let warm = {
            let mut warm = self.warm.lock().unwrap();
            if warm.as_ref().is_some_and(|w| w.session == plan.session_id) {
                warm.take()
            } else {
                None
            }
        }?;
        if without_message(&plan.request) == warm.before {
            return Some(warm);
        }
        tracing::info!(session = %warm.session, "pre-warm discarded: the launch asks for another configuration");
        self.retire_warm(Some(warm)).await;
        None
    }

    /// Stop the engine's pre-warmed CLI, then revoke its credential.
    async fn retire_warm(&self, warm: Option<Warm>) {
        let Some(warm) = warm else {
            return;
        };
        if let Err(error) = tokio::time::timeout(
            Duration::from_secs(5),
            self.engine.discard_prewarm(&warm.session),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")))
        {
            tracing::warn!(session = %warm.session, %error, "pre-warm: the engine did not confirm the discard");
        }
        self.revoke_warm(&warm.session, &warm.generation).await;
    }

    /// Revoke a pre-warm's credential. One that cannot be revoked now is
    /// swept at the next start, against the live set (`LaunchPreparation::sweep`).
    async fn revoke_warm(&self, session: &str, generation: &str) {
        let revoked = tokio::time::timeout(
            Duration::from_secs(5),
            self.preparation.revoke(session, generation),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")));
        if let Err(error) = revoked {
            tracing::warn!(session, %error, "pre-warm: credential revocation failed");
        }
    }
}

impl Warm {
    pub(super) fn generation(&self) -> &str {
        &self.generation
    }

    /// The launch request to send instead of preparing `request` again: the
    /// prepared one, with `request`'s first message and the claim token.
    pub(super) fn request(&self, request: &Value) -> Value {
        let mut prepared = self.prepared.clone();
        if let Some(message) = request.get("first_message").filter(|m| !m.is_null()) {
            prepared["first_message"] = message.clone();
        }
        prepared["warm"] = json!(self.token);
        prepared
    }
}
