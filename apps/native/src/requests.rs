//! Requests the views make of the hub, one enum per bounded context
//! (`docs/architecture/domain-model.md` §6), and the slot machinery they
//! settle in.
//!
//! Each context owns its requests next to its state
//! (`<context>::requests::Request`): the wire calls that answer them
//! (`run`), the slot each settles in (`key`), and what its answer changes in
//! the context's slice (`apply`). [`ContextRequest`] wraps them so one
//! controller loop can start, supersede and settle any of them; a slice holds
//! each answer in a typed [`Slot`], parsed from the hub's reply by a
//! `wire::dto` [`Reply`] impl.
use std::sync::Arc;

use anyhow::Result;
use serde_json::Value;

use crate::controller::View;
use crate::kernel::{Provider, SessionId};
use crate::wire::backend::Backend;

pub use crate::conversation::requests::Request as ConversationRequest;
pub use crate::fleet::requests::Request as FleetRequest;
pub use crate::launch::requests::Request as LaunchRequest;
pub use crate::sessions::requests::Request as SessionsRequest;
pub use crate::shell::requests::Request as ShellRequest;
pub use crate::topology::requests::Request as TopologyRequest;
pub use crate::usage::requests::Request as UsageRequest;
pub use crate::workspace::requests::Request as WorkspaceRequest;

/// How the controller treats one context's requests: which slot each
/// settles in and when one may replace another in flight.
pub trait Policy {
    /// The request slot this request settles in.
    fn key(&self) -> &'static str;
    /// The bus method behind a control, for hiding it from a connection
    /// that cannot call it (and from no connection at all).
    fn method(&self) -> Option<&'static str> {
        None
    }
    /// A write already on its way cannot be recalled: superseding it would
    /// report "superseded" for a change the hub may still apply. A second
    /// one while this is in flight is dropped.
    fn never_superseded(&self) -> bool {
        false
    }
    /// Each accepted request keeps its own job: a newer one in the same slot
    /// never cancels it.
    fn queued(&self) -> bool {
        false
    }
    /// Every reply settles, not only the latest request's.
    fn settles_out_of_order(&self) -> bool {
        false
    }
    /// Re-reading keeps `before`'s answer on screen instead of blanking it
    /// to a spinner (`before_failed`: its answer was an error).
    fn keeps(&self, _before: &Self, _before_failed: bool) -> bool {
        false
    }
    /// The sessions this request asks the hub about or changes, by id.
    /// (Nothing is asked about a session the hub may not know yet: a launch
    /// shown ahead of its receipt.) No default, and every context lists its
    /// variants one by one: a new request that names a session cannot build
    /// until it says so here.
    fn sessions(&self) -> Vec<&str>;
}

macro_rules! context_requests {
    ($($variant:ident($ty:ty)),* $(,)?) => {
        /// A request of any context, as the controller loop carries it.
        #[derive(Clone, Debug)]
        pub enum ContextRequest {
            $($variant($ty),)*
        }

        $(
            impl From<$ty> for ContextRequest {
                fn from(request: $ty) -> Self {
                    Self::$variant(request)
                }
            }

            impl SlotRequest for $ty {
                fn from_context(request: ContextRequest) -> Option<Self> {
                    match request {
                        ContextRequest::$variant(request) => Some(request),
                        #[allow(unreachable_patterns)]
                        _ => None,
                    }
                }
            }
        )*

        impl Policy for ContextRequest {
            fn key(&self) -> &'static str {
                match self {
                    $(Self::$variant(r) => r.key(),)*
                }
            }

            fn method(&self) -> Option<&'static str> {
                match self {
                    $(Self::$variant(r) => r.method(),)*
                }
            }

            fn never_superseded(&self) -> bool {
                match self {
                    $(Self::$variant(r) => r.never_superseded(),)*
                }
            }

            fn queued(&self) -> bool {
                match self {
                    $(Self::$variant(r) => r.queued(),)*
                }
            }

            fn settles_out_of_order(&self) -> bool {
                match self {
                    $(Self::$variant(r) => r.settles_out_of_order(),)*
                }
            }

            fn keeps(&self, before: &Self, before_failed: bool) -> bool {
                match (self, before) {
                    $((Self::$variant(r), Self::$variant(b)) => r.keeps(b, before_failed),)*
                    _ => false,
                }
            }

            fn sessions(&self) -> Vec<&str> {
                match self {
                    $(Self::$variant(r) => r.sessions(),)*
                }
            }
        }

        impl ContextRequest {
            /// Make the wire calls that answer this request.
            pub async fn run(&self, backend: &Backend) -> Result<Value> {
                match self {
                    $(Self::$variant(r) => r.run(backend).await,)*
                }
            }
        }
    };
}

context_requests! {
    Sessions(SessionsRequest),
    Conversation(ConversationRequest),
    Launch(LaunchRequest),
    Fleet(FleetRequest),
    Workspace(WorkspaceRequest),
    Topology(TopologyRequest),
    Shell(ShellRequest),
    Usage(UsageRequest),
}

impl ContextRequest {
    /// This request with `session` left out of it: itself when it does not
    /// name that session, the rest of a write that names several, and
    /// `None` when nothing of it remains.
    pub fn without_session(self, session: &str) -> Option<Self> {
        if !self.sessions().contains(&session) {
            return Some(self);
        }
        match self {
            Self::Sessions(request) => request.without_session(session).map(Self::Sessions),
            _ => None,
        }
    }
}

/// A finished request as its context's `apply` reads it.
#[derive(Clone, Copy, Debug)]
pub struct Settled<'a> {
    /// The request's number (start order).
    pub number: u64,
    /// The hub's reply (`Null` when it failed).
    pub reply: &'a Value,
    /// Why it failed.
    pub error: Option<&'a str>,
}

impl Settled<'_> {
    /// The request succeeded.
    pub fn ok(&self) -> bool {
        self.error.is_none()
    }
}

/// What settling a request asks of the controller loop beyond the owning
/// context's slice: what only the loop holds (the roster, the selection,
/// which views are watched).
#[derive(Clone, Debug)]
pub enum FollowUp {
    /// A project link was saved or removed: what the link matrix resolves
    /// changed.
    LinksChanged,
    /// The hub made a fork of `source`: open it.
    Forked {
        source: SessionId,
        fork: SessionId,
        label: Option<String>,
    },
    /// The hub made a session that goes on with a conversation from a
    /// terminal: open it.
    Continued {
        session: SessionId,
        provider: Provider,
        cwd: String,
        title: String,
    },
    /// A stopped session was deleted from history; the hub forgot it too.
    Forgotten(String),
    /// A linked machine was added or removed: re-read the links.
    PeersChanged,
    /// A session's move began, went on or was cancelled: re-read the moves.
    MovesChanged,
    /// The assistant was closed: the hub ends its session and lists it no
    /// more, with no event to say so.
    LookoutClosed,
    /// A triage change lost its compare-and-swap: re-read the document.
    TriageStale,
    /// This machine answered; the linked ones, which take longer, are next.
    AskLinked(crate::sessions::requests::Request),
}

impl ContextRequest {
    /// Fold a finished request into the slice of the context that owns it,
    /// before its slot settles; see each context's `requests::apply`.
    pub fn apply(&self, settled: &Settled<'_>, view: &mut View) -> Option<FollowUp> {
        match self {
            Self::Sessions(r) => crate::sessions::requests::apply(r, settled, &mut view.sessions),
            Self::Launch(r) => crate::launch::requests::apply(r, settled),
            Self::Workspace(r) => {
                crate::workspace::requests::apply(r, settled, &mut view.workspace)
            }
            Self::Topology(r) => crate::topology::requests::apply(r, settled, &mut view.topology),
            Self::Conversation(_) | Self::Fleet(_) | Self::Shell(_) | Self::Usage(_) => None,
        }
    }
}

/// A context's own request type, as a typed slot stores it.
pub trait SlotRequest: Clone + std::fmt::Debug + Into<ContextRequest> + Sized {
    /// This context's request, if `request` is one.
    fn from_context(request: ContextRequest) -> Option<Self>;
}

/// A request slot still keyed in `View::requests`: its latest request and
/// the hub's raw reply. Tests and fixtures also build answers this way and
/// hand them to `View::put_request`, which parses them into typed slots.
#[derive(Clone, Debug)]
pub struct RequestState {
    pub number: u64,
    pub request: ContextRequest,
    pub loading: bool,
    pub value: Arc<Value>,
    pub error: Option<String>,
}

impl RequestState {
    /// This state without its answer, for code that only needs to know where
    /// the request stands.
    pub fn status(&self) -> Status<'_, ContextRequest> {
        Status {
            number: self.number,
            request: &self.request,
            loading: self.loading,
            error: self.error.as_deref(),
        }
    }
}

/// Where a request slot stands, whatever its answer's type: the latest
/// request's number (start order) and parameters, whether it is in flight,
/// and why it failed. Read by key ([`AnySlot::status`]) it carries no
/// request (`R = ()`).
#[derive(Debug)]
pub struct Status<'a, R = ()> {
    pub number: u64,
    pub request: &'a R,
    pub loading: bool,
    pub error: Option<&'a str>,
}

impl<R> Clone for Status<'_, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> Copy for Status<'_, R> {}

impl<'a, R> Status<'a, R> {
    /// The same status without its request.
    pub fn erased(self) -> Status<'a> {
        Status {
            number: self.number,
            request: &(),
            loading: self.loading,
            error: self.error,
        }
    }
}

/// A request slot whose answer is parsed into `T` where the request
/// completes (the controller), so views read a domain type rather than the
/// hub's JSON. `R` is the owning context's request type. It keeps
/// [`RequestState`]'s semantics: `number` orders requests, `loading` covers
/// the latest one, `error` is why it failed, and `value` is the latest answer
/// (kept through a reload only where the request's policy says so).
#[derive(Debug)]
pub struct Slot<T, R> {
    pub number: u64,
    /// The latest request; `None` until one is made.
    pub request: Option<R>,
    pub loading: bool,
    pub value: Option<Arc<T>>,
    /// The request `value` answered: older than `number` while a re-read
    /// that keeps the last answer runs.
    pub answered: u64,
    pub error: Option<String>,
}

impl<T, R> Default for Slot<T, R> {
    fn default() -> Self {
        Self {
            number: 0,
            request: None,
            loading: false,
            value: None,
            answered: 0,
            error: None,
        }
    }
}

impl<T, R: Clone> Clone for Slot<T, R> {
    fn clone(&self) -> Self {
        Self {
            number: self.number,
            request: self.request.clone(),
            loading: self.loading,
            value: self.value.clone(),
            answered: self.answered,
            error: self.error.clone(),
        }
    }
}

impl<T, R> Slot<T, R> {
    /// Where the slot stands; `None` until a request is made.
    pub fn status(&self) -> Option<Status<'_, R>> {
        Some(Status {
            number: self.number,
            request: self.request.as_ref()?,
            loading: self.loading,
            error: self.error.as_deref(),
        })
    }

    /// The answer, once the latest request settled without an error.
    pub fn ready(&self) -> Option<&T> {
        self.ready_shared().map(Arc::as_ref)
    }

    /// [`Self::ready`], shared.
    pub fn ready_shared(&self) -> Option<&Arc<T>> {
        if self.loading || self.error.is_some() {
            return None;
        }
        self.value.as_ref()
    }

    /// The latest request is in flight.
    pub fn is_loading(&self) -> bool {
        self.loading
    }

    /// Why the latest request failed, once it settled (empty errors skipped).
    pub fn failure(&self) -> Option<&str> {
        self.error
            .as_deref()
            .filter(|e| !self.loading && !e.is_empty())
    }
}

/// The answer of a request whose views only need to know that it settled
/// (and why it failed): every reply parses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Done;

impl Reply for Done {
    fn parse(_: &Value) -> Option<Self> {
        Some(Done)
    }
}

/// A slot answer's parse from the hub's reply. `None` is "no answer", as a
/// view would read a reply that is not the expected shape.
pub trait Reply: Sized {
    fn parse(reply: &Value) -> Option<Self>;
}

/// A [`RequestState`] read into a typed slot, as the controller would have
/// filled it (tests and fixtures build states this way).
impl<T: Reply, R: SlotRequest> From<RequestState> for Slot<T, R> {
    fn from(state: RequestState) -> Self {
        Self {
            number: state.number,
            answered: state.number,
            value: state
                .error
                .is_none()
                .then(|| T::parse(&state.value))
                .flatten()
                .map(Arc::new),
            request: R::from_context(state.request),
            loading: state.loading,
            error: state.error,
        }
    }
}

/// A typed slot as the controller drives it, whatever its answer type.
pub trait AnySlot {
    fn status(&self) -> Option<Status<'_>>;
    /// The latest request, as the controller carries it.
    fn request(&self) -> Option<ContextRequest>;
    /// A request starts: in flight, no error; the last answer stays only
    /// when `keep` (a re-read of the same thing).
    fn begin(&mut self, number: u64, request: ContextRequest, keep: bool);
    /// The request finished: parse its reply, or record why it failed.
    fn finish(
        &mut self,
        number: u64,
        request: ContextRequest,
        reply: &Value,
        error: Option<String>,
    );
    /// Forget the slot (another session was selected).
    fn clear(&mut self);
    /// The connection dropped with the request in flight.
    fn lose(&mut self, error: &str);
    /// Hold `state` as it stands (tests and fixtures; see [`Slot::from`]).
    fn put(&mut self, state: RequestState);
}

impl<T: Reply + std::fmt::Debug, R: SlotRequest> AnySlot for Slot<T, R> {
    fn status(&self) -> Option<Status<'_>> {
        Slot::status(self).map(Status::erased)
    }

    fn request(&self) -> Option<ContextRequest> {
        self.request.clone().map(Into::into)
    }

    fn begin(&mut self, number: u64, request: ContextRequest, keep: bool) {
        self.number = number;
        self.request = R::from_context(request);
        self.loading = true;
        self.error = None;
        if !keep {
            self.value = None;
        }
    }

    fn finish(
        &mut self,
        number: u64,
        request: ContextRequest,
        reply: &Value,
        error: Option<String>,
    ) {
        self.number = number;
        self.answered = number;
        self.request = R::from_context(request);
        self.loading = false;
        self.value = error
            .is_none()
            .then(|| T::parse(reply))
            .flatten()
            .map(Arc::new);
        self.error = error;
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn put(&mut self, state: RequestState) {
        *self = state.into();
    }

    fn lose(&mut self, error: &str) {
        if self.loading {
            self.loading = false;
            self.error = Some(error.to_owned());
        }
    }
}

/// `slot(key)` / `slot_mut(key)` for a slice's typed slots, from one
/// `"key" => field` list, so the controller can drive them by key.
#[macro_export]
macro_rules! typed_slots {
    ($state:ty { $($key:literal => $field:ident),* $(,)? }) => {
        impl $state {
            /// The keys of this slice's typed request slots.
            pub const SLOT_KEYS: &'static [&'static str] = &[$($key),*];

            /// The typed slot for request `key`, if this slice owns it.
            pub fn slot(&self, key: &str) -> Option<&dyn $crate::requests::AnySlot> {
                match key {
                    $($key => Some(&self.$field),)*
                    _ => None,
                }
            }

            /// [`Self::slot`], to drive.
            pub fn slot_mut(&mut self, key: &str) -> Option<&mut dyn $crate::requests::AnySlot> {
                match key {
                    $($key => Some(&mut self.$field),)*
                    _ => None,
                }
            }
        }
    };
}
