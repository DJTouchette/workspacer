//! `browser.*` on the bus, but for the recordings' own methods.
use super::{
    agent::{Act, Open},
    owner::{Navigate, Watch},
    service::Browsers,
};
use crate::{
    Caller, Registrar,
    runtime::params::parse,
    services::workspace::tickets::write::{in_person, owner},
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;
use workspacer_kernel::methods;

/// An agent's call: its Session is the one its token names
/// (`admission::sanitize`), never a parameter of its own.
fn session(caller: &Caller, params: &Value, method: &str) -> Result<String> {
    let claimed = params["callerSessionId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != super::world::YOU);
    match claimed {
        Some(id) if !caller.federated && caller.plugin_id.is_empty() => Ok(id.to_owned()),
        _ => bail!("{method}: only an agent's own session can do this"),
    }
}

/// Register an agent method: whose Browser, then the typed parameters.
#[track_caller]
fn agent<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Browsers>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Browsers>, String, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.handler(method, move |caller, params: Value| {
        let call = session(&caller, &params, method).and_then(|key| {
            let params = parse::<P>(params).map_err(|error| anyhow!("{method}: {error}"))?;
            Ok(handler(service.clone(), key, params))
        });
        async move { call?.await }
    });
}

/// Register an owner method: the check, then the typed parameters. `handler`
/// itself runs in the order the calls came.
#[track_caller]
fn owned<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Browsers>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Browsers>, Caller, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    checked(
        registrar,
        method,
        service,
        |caller, _, method| owner(caller, method),
        handler,
    );
}

/// The same for what a linked hub may do too, when the owner lets it.
#[track_caller]
fn shown<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Browsers>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Browsers>, Caller, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    checked(registrar, method, service, viewer, handler);
}

/// The owner, or a linked hub they let show their agents' browsers. Their own
/// browser is theirs alone.
fn viewer(caller: &Caller, params: &Value, method: &str) -> Result<()> {
    if !caller.shows_browsers {
        return owner(caller, method);
    }
    let session = params["sessionId"].as_str().unwrap_or_default().trim();
    if !crate::auth::linkable_browser(session) {
        bail!("{method}: only an agent's browser is shown to a linked machine");
    }
    Ok(())
}

/// The same with another check of who may call.
#[track_caller]
fn checked<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Browsers>,
    check: fn(&Caller, &Value, &str) -> Result<()>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Browsers>, Caller, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.handler(method, move |caller, params: Value| {
        let call = check(&caller, &params, method).and_then(|()| {
            let params = parse::<P>(params)
                // It may be input to a password field, so say no more.
                .map_err(|_| anyhow!("{method}: a parameter is missing or of the wrong kind"))?;
            Ok(handler(service.clone(), caller, params))
        });
        async move { call?.await }
    });
}

/// Who answers whether a site may be opened: the user in person, or a paired
/// device they let do it. Never an agent, nor the hub's own services, which
/// act for agents.
fn site_decider(caller: &Caller, _: &Value, method: &str) -> Result<()> {
    let device = crate::auth::may_decide_sites(method, caller.decider.as_deref())
        && caller.scope == "operator"
        && !caller.federated
        && caller.plugin_id.is_empty();
    if !device && !in_person(caller) {
        bail!("{method} is for the user in person, or a paired device allowed to answer for sites");
    }
    Ok(())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Nothing {}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Screenshot {
    full_page: bool,
    #[serde(rename = "ref")]
    element: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Logs {
    kind: String,
    clear: bool,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Evaluate {
    expression: String,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct Close {
    tab: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    session_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inputs {
    session_id: String,
    events: Vec<Value>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pick {
    session_id: String,
    x: f64,
    y: f64,
    /// All that is told of the element, and a picture of it; else only what
    /// the client needs to outline it.
    #[serde(default)]
    picture: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Decide {
    session_id: String,
    id: String,
    allow: bool,
    #[serde(default)]
    remember: bool,
}
#[derive(Deserialize)]
struct Site {
    site: String,
}

pub(super) fn install(registrar: &mut Registrar, service: &Arc<Browsers>) {
    agent(
        registrar,
        methods::BROWSER_OPEN,
        service,
        |s, key, p: Open| async move { s.open(&key, p).await },
    );
    agent(
        registrar,
        methods::BROWSER_SNAPSHOT,
        service,
        |s, key, _: Nothing| async move { s.snapshot(&key).await },
    );
    agent(
        registrar,
        methods::BROWSER_ACT,
        service,
        |s, key, p: Act| async move { s.act(&key, p).await },
    );
    agent(
        registrar,
        methods::BROWSER_SCREENSHOT,
        service,
        |s, key, p: Screenshot| async move {
            s.screenshot(&key, p.full_page, p.element.as_deref()).await
        },
    );
    agent(
        registrar,
        methods::BROWSER_LOGS,
        service,
        |s, key, p: Logs| async move { s.logs(&key, &p.kind, p.clear) },
    );
    agent(
        registrar,
        methods::BROWSER_EVALUATE,
        service,
        |s, key, p: Evaluate| async move { s.evaluate(&key, &p.expression).await },
    );
    agent(
        registrar,
        methods::BROWSER_CLOSE,
        service,
        |s, key, p: Close| async move {
            match p.tab {
                Some(tab) => s.close_tab(&key, &tab).await?,
                None => s.end(&key).await,
            }
            Ok(json!({"ok": true}))
        },
    );

    owned(
        registrar,
        methods::BROWSER_LIST,
        service,
        |s, _, _: Nothing| async move { Ok(s.list()) },
    );
    shown(
        registrar,
        methods::BROWSER_NAVIGATE,
        service,
        |s, _, p: Navigate| async move { s.navigate(p).await },
    );
    shown(
        registrar,
        methods::BROWSER_WATCH,
        service,
        |s, caller, p: Watch| async move { s.watch(caller.connection_id, &p) },
    );
    shown(
        registrar,
        methods::BROWSER_UNWATCH,
        service,
        |s, caller, p: Target| async move { Ok(s.unwatch(caller.connection_id, &p.session_id)) },
    );
    shown(
        registrar,
        methods::BROWSER_INPUT,
        service,
        |s, _, p: Inputs| {
            // Here, not in the future: those of several calls may run at once.
            let sent = s.input(p.session_id.trim(), p.events);
            async move { sent }
        },
    );
    owned(
        registrar,
        methods::BROWSER_PICK,
        service,
        |s, _, p: Pick| async move { s.pick(p.session_id.trim(), (p.x, p.y), p.picture).await },
    );
    checked(
        registrar,
        methods::BROWSER_DECIDE_SITE,
        service,
        site_decider,
        |s, caller, p: Decide| async move {
            let session = p.session_id.trim();
            // A device answers for the one browser it was asked about. What
            // counts for every browser from now on, and the user's own
            // browser, are decided where they are seen.
            if !in_person(&caller) && (p.remember || session == super::world::YOU) {
                bail!("a paired device can only allow a site once, for an agent's browser");
            }
            s.decide(session, &p.id, p.allow, p.remember)?;
            Ok(json!({"ok": true}))
        },
    );
    owned(
        registrar,
        methods::BROWSER_FORGET_SITE,
        service,
        |s, _, p: Site| async move {
            s.forget_site(p.site.trim())?;
            Ok(json!({"ok": true}))
        },
    );
    owned(
        registrar,
        methods::BROWSER_END,
        service,
        |s, _, p: Target| async move {
            s.end(p.session_id.trim()).await;
            Ok(json!({"ok": true}))
        },
    );
}
