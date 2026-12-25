//! The web server artifacts are read from: on this machine alone, and on a
//! port of its own, since the built-in browser never opens the hub's others.
//!
//! - `/<id>/` is an artifact and `/<id>/<picture>` one of its pictures.
//! - `/<key>/` lists them for the owner, `/<key>/design/` shows the design.
//!
//! There is no sign-in: whoever knows an id reads that page and no other, and
//! only `artifacts.open` tells the key. A page runs its own scripts, but in an
//! origin of its own (`sandbox`), so none reads another's, and with no network.
use super::{Artifacts, page, store};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use std::sync::Arc;

const PAGE: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data: blob:; media-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox allow-scripts allow-modals allow-popups allow-popups-to-escape-sandbox";
/// The owner's list: no script, and forms that delete.
const LIST: &str = "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub(super) async fn start(artifacts: &Arc<Artifacts>) {
    let mut server = artifacts.store.server();
    // The port of last time, so addresses in old chats go on working.
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", server.port)).await {
        Ok(listener) => Ok(listener),
        Err(_) => tokio::net::TcpListener::bind(("127.0.0.1", 0)).await,
    };
    let (listener, address) = match listener.and_then(|l| Ok((l.local_addr()?, l))) {
        Ok((address, listener)) => (listener, address),
        Err(error) => {
            eprintln!("artifacts cannot be shown: {error}");
            return;
        }
    };
    server.port = address.port();
    if let Err(error) = artifacts.store.keep_server(&server) {
        eprintln!("the artifacts' port was not kept: {error:#}");
    }
    let _ = artifacts.address.set(address);
    let app = axum::Router::new()
        .fallback(answer)
        .with_state(artifacts.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    *artifacts.server.lock().unwrap() = Some(task);
}

fn html(policy: &'static str, body: String) -> Response {
    with(policy, "text/html; charset=utf-8", body.into())
}

fn with(policy: &'static str, kind: &'static str, body: Body) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

fn missing() -> Response {
    let body = "<!doctype html><title>Not here</title><p>There is no such artifact. It may have been deleted.";
    (StatusCode::NOT_FOUND, html(PAGE, body.into())).into_response()
}

async fn answer(State(artifacts): State<Arc<Artifacts>>, request: Request) -> Response {
    // A name that resolves here is not this server's: a site that points its
    // own name at this machine gets nothing.
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.rsplit_once(':'))
        .map(|(name, _)| name);
    if !matches!(host, Some("127.0.0.1" | "localhost")) {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let (method, path) = (request.method().clone(), request.uri().path().to_owned());
    tokio::task::spawn_blocking(move || route(&artifacts, &method, &path))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn route(artifacts: &Artifacts, method: &Method, path: &str) -> Response {
    let store = &artifacts.store;
    let mut parts = path.trim_start_matches('/').splitn(2, '/');
    let first = parts.next().unwrap_or_default();
    let Some(rest) = parts.next() else {
        // The pictures' names are relative to the folder.
        return if store::is_id(first) {
            Redirect::permanent(&format!("/{first}/")).into_response()
        } else {
            missing()
        };
    };
    let reading = matches!(*method, Method::GET | Method::HEAD);
    if crate::auth::credential_eq(&store.server().key, first) {
        if let Some(id) = rest.strip_prefix("delete/") {
            if method != Method::POST {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            }
            // Deleted already is as good.
            let _ = store.delete(id);
            return Redirect::to(&format!("/{first}/")).into_response();
        }
        return match rest {
            _ if !reading => StatusCode::METHOD_NOT_ALLOWED.into_response(),
            "" => html(
                LIST,
                page::all(&artifacts.design.styles(), &store.list(), store.bytes()),
            ),
            "design/" => html(PAGE, page::sample(&artifacts.design.styles())),
            _ => missing(),
        };
    }
    if !reading {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if rest.is_empty() {
        return match (store.get(first), store.content(first)) {
            (Ok(artifact), Ok(content)) => html(
                PAGE,
                page::artifact(&artifacts.design.styles(), &artifact, &content),
            ),
            _ => missing(),
        };
    }
    match store.picture(first, rest) {
        Some((bytes, kind)) => with(PAGE, kind, bytes.into()),
        None => missing(),
    }
}
