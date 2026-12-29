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
//! **Per client.** Each client, that is each hub bus connection, holds at
//! most one; its next one replaces it, and its cancel discards only its
//! own. A client is a connection, not a window: the native app has one bus
//! connection per process, shared by all its windows (they settle to one
//! pre-warm between them), so keying separates app instances, TUI and
//! remote clients, and the calls a provider relay forwards (the relay opens
//! one local connection per upstream caller, and closes it when that caller
//! disconnects or after 60 s without a call, or [`PREWARM_TTL`] after its
//! last `launch.prewarm`, so a relayed pre-warm is not cut short by the
//! relay's idle sweep). One per session (a second of the same session
//! replaces the first, whoever asked: two CLIs never resume one session),
//! and at most [`MAX_PREWARMS`] in all, the oldest going first. Any
//! client's launch of the session adopts it.
//!
//! A client's pre-warms are discarded when its connection closes
//! ([`Lifecycle::connection_closed`], then
//! [`Lifecycle::discard_prewarms_of`]). The hub remembers the last
//! [`MAX_CLOSED`] closed connections: a pre-warm a closed client asked for
//! that was still on its way (waiting on the engine's inventory, or
//! starting) is discarded as it lands rather than held for nobody until
//! its TTL, and a cancel naming a session takes another client's pre-warm
//! of it only when that client's connection has closed (a client that
//! reconnected has a new connection id; a live client's pre-warm is never
//! taken by another's cancel).
//!
//! Never while a launch holds the lifecycle, and discarded after
//! [`PREWARM_TTL`] if nothing adopts it. A cancel that arrives while its
//! pre-warm is still being prepared or started is remembered, and that
//! pre-warm is discarded as it lands. It is no registered session, so the
//! engine's idle shutdown never sees it: the TTL is its idle deadline. Once
//! adopted it is an ordinary session, idle shutdown included.
use super::{Lifecycle, Phase, Plan, validate};
use anyhow::Result;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// How long an unadopted pre-warm is kept. Clients discard theirs sooner,
/// when the user looks elsewhere.
pub const PREWARM_TTL: Duration = Duration::from_secs(5 * 60);

/// The most pre-warms the hub holds at once, across clients.
pub const MAX_PREWARMS: usize = 3;

/// Who asked for a pre-warm: the client's bus connection.
pub type Owner = u64;

/// How many closed connections the hub remembers (see the module docs).
/// A pre-warm is on its way for seconds, so this outlasts any of them.
pub const MAX_CLOSED: usize = 1024;

pub(super) struct Warm {
    owner: Owner,
    session: String,
    generation: String,
    /// The engine's claim token for it.
    token: String,
    /// The launch request as resolved, before preparation.
    before: Value,
    /// The launch request after preparation.
    prepared: Value,
}

/// The pre-warm being prepared or started now (one at a time: it holds the
/// lifecycle's operations lock).
struct Pending {
    owner: Owner,
    session: String,
    /// A cancel for it arrived: it is discarded as it lands.
    cancelled: bool,
}

/// The hub's pre-warms.
#[derive(Default)]
pub(super) struct Warms {
    /// Oldest first.
    held: Vec<Warm>,
    pending: Option<Pending>,
    /// The connections that closed, newest last, at most [`MAX_CLOSED`].
    closed: std::collections::VecDeque<Owner>,
}

impl Warms {
    /// Take out the held pre-warms `take` selects.
    fn take(&mut self, mut take: impl FnMut(&Warm) -> bool) -> Vec<Warm> {
        let mut taken = Vec::new();
        let mut at = 0;
        while at < self.held.len() {
            if take(&self.held[at]) {
                taken.push(self.held.remove(at));
            } else {
                at += 1;
            }
        }
        taken
    }

    fn closed(&self, owner: Owner) -> bool {
        self.closed.contains(&owner)
    }
}

/// The launch request with its first message left out: what a pre-warm and
/// the launch that adopts it must agree on.
fn without_message(request: &Value) -> Value {
    let mut request = request.clone();
    if let Some(map) = request.as_object_mut() {
        map.remove("first_message");
        map.remove("first_message_uuid");
        map.remove("warm");
    }
    request
}

impl Lifecycle {
    /// Start `plan`'s session ahead of its next message. `plan` is a resume
    /// of a paused Claude stream session, with no message. Answers
    /// `{"prewarmed": true}` or `{"prewarmed": false, "reason"}`.
    pub async fn prewarm(self: &Arc<Self>, plan: Plan) -> Result<Value> {
        self.prewarm_by(0, plan, PREWARM_TTL).await
    }

    /// [`Self::prewarm`] with its own TTL.
    #[doc(hidden)]
    pub async fn prewarm_for(self: &Arc<Self>, plan: Plan, ttl: Duration) -> Result<Value> {
        self.prewarm_by(0, plan, ttl).await
    }

    /// [`Self::prewarm`] for client `owner`, replacing that client's own
    /// pre-warm, with its own TTL.
    pub async fn prewarm_by(
        self: &Arc<Self>,
        owner: Owner,
        plan: Plan,
        ttl: Duration,
    ) -> Result<Value> {
        let service = self.clone();
        tokio::spawn(async move { service.prewarm_owned(owner, plan, ttl).await }).await?
    }

    async fn prewarm_owned(
        self: &Arc<Self>,
        owner: Owner,
        mut plan: Plan,
        ttl: Duration,
    ) -> Result<Value> {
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
        // The message it is for will be refused.
        if super::worktree_taken_over(&plan).is_some() {
            return skip("worktree-taken");
        }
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
        // This client's last one, any of the session, and past the cap the
        // oldest: retired before the new one starts.
        let replaced = {
            let mut warms = self.warm.lock().unwrap();
            // The client went while this waited: nobody would hold it.
            if warms.closed(owner) {
                return skip("closed");
            }
            let mut taken = warms.take(|w| w.owner == owner || w.session == session);
            while warms.held.len() >= MAX_PREWARMS {
                taken.push(warms.held.remove(0));
            }
            warms.pending = Some(Pending {
                owner,
                session: session.clone(),
                cancelled: false,
            });
            taken
        };
        for warm in replaced {
            self.retire_warm(Some(warm)).await;
        }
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
            self.warm.lock().unwrap().pending = None;
            self.revoke_warm(&session, &generation).await;
            return Err(error);
        }
        let prepared = plan.request.clone();
        plan.request["warm"] = json!(token);
        let warm = Warm {
            owner,
            session: session.clone(),
            generation: generation.clone(),
            token,
            before,
            prepared,
        };
        if self.cancelled_pending() {
            self.warm.lock().unwrap().pending = None;
            self.revoke_warm(&session, &generation).await;
            return skip("cancelled");
        }
        let answer = self.phase("prewarm", self.engine.prewarm(&plan)).await;
        let landed = match answer {
            Ok(answer) if answer["prewarmed"] == true => Ok(()),
            Ok(answer) => Err(Some(
                answer["reason"].as_str().unwrap_or("engine").to_owned(),
            )),
            Err(error) => {
                // The engine may have started it before the answer was lost,
                // or may yet: a discard by its token covers both.
                self.warm.lock().unwrap().pending = None;
                self.retire_warm(Some(warm)).await;
                return Err(error);
            }
        };
        if let Err(reason) = landed {
            self.warm.lock().unwrap().pending = None;
            self.revoke_warm(&session, &generation).await;
            return Ok(json!({"prewarmed": false, "reason": reason}));
        }
        // Held, unless a cancel came for it meanwhile.
        let cancelled = {
            let mut warms = self.warm.lock().unwrap();
            let cancelled =
                warms.pending.take().is_some_and(|p| p.cancelled) || warms.closed(owner);
            if cancelled {
                Some(warm)
            } else {
                warms.held.push(warm);
                None
            }
        };
        if let Some(warm) = cancelled {
            tracing::info!(session = %session, "pre-warm discarded: cancelled while it started");
            self.retire_warm(Some(warm)).await;
            return skip("cancelled");
        }
        tracing::info!(session = %session, provider = "claude", stage = "prewarm_ready",
            elapsed_ms = started.elapsed().as_millis() as u64, "spawn-timing");
        let service = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            if let Some(service) = service.upgrade() {
                let expired = service
                    .warm
                    .lock()
                    .unwrap()
                    .take(|w| w.generation == generation);
                for warm in expired {
                    service.retire_warm(Some(warm)).await;
                }
            }
        });
        Ok(json!({"prewarmed": true}))
    }

    /// Whether the pending pre-warm was cancelled.
    fn cancelled_pending(&self) -> bool {
        self.warm
            .lock()
            .unwrap()
            .pending
            .as_ref()
            .is_some_and(|p| p.cancelled)
    }

    /// Discard every client's pre-warm (of `session` only, when one is
    /// named). Returns whether there was one. A launch that has already
    /// taken it is not affected.
    pub async fn discard_prewarm(&self, session: Option<&str>) -> bool {
        self.discard_matching(|_, _, w_session| session.is_none_or(|s| s == w_session))
            .await
    }

    /// Discard client `owner`'s pre-warm (of `session` only, when one is
    /// named): the user looked elsewhere. A live client's is never taken by
    /// another's cancel. A cancel naming a session also takes a pre-warm of
    /// it held for a client whose connection has closed (one that
    /// reconnected has a new connection, so the pre-warm it asked for is
    /// under its old one; its close discards it too, so this only covers
    /// the moments before that lands). One still being prepared or started
    /// is discarded as it lands. Returns whether there was one.
    pub async fn discard_prewarm_by(&self, owner: Owner, session: Option<&str>) -> bool {
        if self
            .discard_matching(|_, w_owner, w_session| {
                w_owner == owner && session.is_none_or(|s| s == w_session)
            })
            .await
        {
            return true;
        }
        match session {
            Some(session) => {
                self.discard_matching(|warms, w_owner, w_session| {
                    w_session == session && warms.closed(w_owner)
                })
                .await
            }
            None => false,
        }
    }

    /// Whether client `owner` holds a pre-warm, or has one starting.
    pub fn holds_prewarm(&self, owner: Owner) -> bool {
        let warms = self.warm.lock().unwrap();
        warms.held.iter().any(|w| w.owner == owner)
            || warms.pending.as_ref().is_some_and(|p| p.owner == owner)
    }

    /// Client `owner`'s connection closed: remember it (see the module
    /// docs), at once and without awaiting anything, so a pre-warm of it
    /// still on its way is discarded as it lands. Returns whether it holds
    /// a pre-warm, or has one starting, for [`Self::discard_prewarms_of`].
    pub fn connection_closed(&self, owner: Owner) -> bool {
        let mut warms = self.warm.lock().unwrap();
        if !warms.closed(owner) {
            if warms.closed.len() >= MAX_CLOSED {
                warms.closed.pop_front();
            }
            warms.closed.push_back(owner);
        }
        warms.held.iter().any(|w| w.owner == owner)
            || warms.pending.as_ref().is_some_and(|p| p.owner == owner)
    }

    /// Client `owner` disconnected: discard every pre-warm it holds (one
    /// still starting is discarded as it lands). Its next connection has
    /// another id, so nothing it sends could name these again.
    pub async fn discard_prewarms_of(&self, owner: Owner) -> bool {
        self.discard_matching(|_, w_owner, _| w_owner == owner)
            .await
    }

    /// Discard the pre-warms `matches` selects (by owner and session), one
    /// still starting included (discarded as it lands).
    async fn discard_matching(&self, matches: impl Fn(&Warms, Owner, &str) -> bool) -> bool {
        let (taken, pending) = {
            let mut warms = self.warm.lock().unwrap();
            let selected: Vec<bool> = warms
                .held
                .iter()
                .map(|w| matches(&warms, w.owner, &w.session))
                .collect();
            let mut selected = selected.into_iter();
            let taken = warms.take(|_| selected.next().unwrap_or(false));
            let pending = warms
                .pending
                .as_ref()
                .is_some_and(|p| matches(&warms, p.owner, &p.session));
            if pending && let Some(p) = warms.pending.as_mut() {
                p.cancelled = true;
            }
            (taken, pending)
        };
        let found = !taken.is_empty() || pending;
        for warm in taken {
            self.retire_warm(Some(warm)).await;
        }
        found
    }

    /// The session pre-warmed last, if any.
    pub fn prewarmed(&self) -> Option<String> {
        self.warm
            .lock()
            .unwrap()
            .held
            .last()
            .map(|w| w.session.clone())
    }

    /// Every session pre-warmed now, oldest first.
    pub fn prewarmed_sessions(&self) -> Vec<String> {
        self.warm
            .lock()
            .unwrap()
            .held
            .iter()
            .map(|w| w.session.clone())
            .collect()
    }

    /// For a launch of `plan`'s session, holding the lifecycle: the
    /// pre-warm it adopts, when it asks for exactly the launch that was
    /// prepared. A pre-warm of the session that differs is discarded, so its
    /// CLI never runs beside the launch's. Pre-warms of other sessions are
    /// left alone.
    pub(super) async fn adopt_prewarm(&self, plan: &Plan) -> Option<Warm> {
        let mut taken = self
            .warm
            .lock()
            .unwrap()
            .take(|w| w.session == plan.session_id);
        let adopted = taken
            .iter()
            .position(|w| without_message(&plan.request) == w.before)
            .map(|at| taken.remove(at));
        for warm in taken {
            tracing::info!(session = %warm.session, "pre-warm discarded: the launch asks for another configuration");
            self.retire_warm(Some(warm)).await;
        }
        adopted
    }

    /// Stop the engine's pre-warmed CLI (by its token, so never a newer
    /// pre-warm of the session), then revoke its credential.
    pub(super) async fn retire_warm(&self, warm: Option<Warm>) {
        let Some(warm) = warm else {
            return;
        };
        self.discard_engine_warm(&warm).await;
        self.revoke_warm(&warm.session, &warm.generation).await;
    }

    /// Ask the engine to stop `warm`'s CLI unless a spawn claimed it.
    pub(super) async fn discard_engine_warm(&self, warm: &Warm) {
        if let Err(error) = tokio::time::timeout(
            Duration::from_secs(5),
            self.engine.discard_prewarm(&warm.session, &warm.token),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")))
        {
            tracing::warn!(session = %warm.session, %error, "pre-warm: the engine did not confirm the discard");
        }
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
        for key in ["first_message", "first_message_uuid"] {
            if let Some(value) = request.get(key).filter(|v| !v.is_null()) {
                prepared[key] = value.clone();
            }
        }
        prepared["warm"] = json!(self.token);
        prepared
    }
}
