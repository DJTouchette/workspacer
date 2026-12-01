//! Bus method registration: which handler owns each host method, where it
//! was registered, and which context's install registered it.
//!
//! Each method has exactly one owner. [`Registrar::handler`] panics on a
//! duplicate, naming both sites; [`Registrar::fallback_handler`] installs a
//! default only when no owner registered first; [`Registrar::replace_handler`]
//! is the explicit override. Contexts bracket their registrations with
//! [`Registrar::enter`] and [`Registrar::leave`], so `services::namespaces`
//! can hold every method to the context that owns its namespace.
use super::{Caller, Handler};
use crate::services::namespaces::Context;
use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, panic::Location, sync::Arc};

/// The host-owned handler table, filled before admission opens.
#[derive(Default)]
pub struct Registrar {
    handlers: BTreeMap<String, Handler>,
    /// Where each handler was registered, so a duplicate names both sites.
    sites: BTreeMap<String, &'static Location<'static>>,
    /// The context whose install is registering now ([`Registrar::enter`]).
    context: Option<Context>,
    /// Which context registered each handler; `None` outside any install.
    contexts: BTreeMap<String, Option<Context>>,
}

impl Registrar {
    /// Attribute the handlers registered from here on to `context`, until
    /// [`Registrar::leave`]. Installs do not nest.
    pub(crate) fn enter(&mut self, context: Context) -> &mut Self {
        if let Some(open) = self.context {
            panic!("{context} install entered while {open} is still registering");
        }
        self.context = Some(context);
        self
    }
    /// End the registrations of the context [`Registrar::enter`] named.
    pub(crate) fn leave(&mut self) -> &mut Self {
        self.context = None;
        self
    }
    /// Register the owner of `method`. Registering a method that already has
    /// a handler panics, in every build, naming both registration sites.
    #[track_caller]
    pub fn handler<F, Fut>(&mut self, method: impl Into<String>, handler: F) -> &mut Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        let method = method.into();
        let site = Location::caller();
        if let Some(first) = self.sites.get(&method) {
            panic!("bus method {method} registered twice: first at {first}, again at {site}");
        }
        self.install(method, site, handler)
    }
    /// Register the owner of `method` as a typed handler: the call's
    /// parameters parse into `P` (see `runtime::params` for the leniency
    /// rules) and its result `R` serializes back. Duplicates panic as with
    /// [`Registrar::handler`].
    #[track_caller]
    pub fn typed<P, R, F, Fut>(&mut self, method: impl Into<String>, handler: F) -> &mut Self
    where
        P: DeserializeOwned + Send + 'static,
        R: Serialize,
        F: Fn(Caller, P) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R>> + Send + 'static,
    {
        self.handler(method, move |caller, params| {
            let call = super::params::parse::<P>(params).map(|params| handler(caller, params));
            async move { Ok(serde_json::to_value(call?.await?)?) }
        })
    }
    /// Install `handler` only when no owner registered `method` already: a
    /// default that a more specific owner (an embedding host, a configured
    /// provider) may supply first. It never displaces an existing handler.
    #[track_caller]
    pub fn fallback_handler<F, Fut>(&mut self, method: impl Into<String>, handler: F) -> &mut Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        let method = method.into();
        if self.handlers.contains_key(&method) {
            return self;
        }
        self.install(method, Location::caller(), handler)
    }
    /// Replace the handler an earlier owner registered for `method` on purpose.
    /// Panics when nothing is registered: a replacement with nothing to
    /// replace is a registration-order bug. Say at the call site why it wins.
    #[track_caller]
    pub fn replace_handler<F, Fut>(&mut self, method: impl Into<String>, handler: F) -> &mut Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        let method = method.into();
        let site = Location::caller();
        if !self.handlers.contains_key(&method) {
            panic!("bus method {method} replaced at {site} but never registered");
        }
        self.install(method, site, handler)
    }
    fn install<F, Fut>(
        &mut self,
        method: String,
        site: &'static Location<'static>,
        handler: F,
    ) -> &mut Self
    where
        F: Fn(Caller, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.sites.insert(method.clone(), site);
        self.contexts.insert(method.clone(), self.context);
        self.handlers
            .insert(method, Arc::new(move |c, p| Box::pin(handler(c, p))));
        self
    }
    /// Every registered method with the source location that registered it.
    pub fn registered_methods(&self) -> impl Iterator<Item = (&str, &'static Location<'static>)> {
        self.sites
            .iter()
            .map(|(method, site)| (method.as_str(), *site))
    }
    /// Every registered method with the context whose install registered it
    /// (`None`: registered outside any context install, e.g. by the host).
    pub fn registered_contexts(&self) -> impl Iterator<Item = (&str, Option<Context>)> {
        self.contexts
            .iter()
            .map(|(method, context)| (method.as_str(), *context))
    }
    pub(crate) fn get(&self, method: &str) -> Option<&Handler> {
        self.handlers.get(method)
    }
    pub(crate) fn contains(&self, method: &str) -> bool {
        self.handlers.contains_key(method)
    }
    pub(crate) fn methods(&self) -> impl Iterator<Item = &String> {
        self.handlers.keys()
    }
}
