//! The web server boards are read from: on this machine alone, and on a
//! port of its own, since the built-in browser never opens the hub's others.
//!
//! - `/<id>/` is a board and `/<id>/<picture>` one of its pictures.
//! - `/<key>/` lists them for the owner to keep, rename and delete, `/<key>/design/` shows the design.
//!
//! There is no sign-in: whoever knows an id reads that page and no other, and
//! only `boards.open` tells the key. A page runs its own scripts, but in an
//! origin of its own (`sandbox`), so none reads another's, and it can load
//! nothing from the network (what it can still send:
//! `docs/native-threat-model.md`).
use super::{Boards, page, store};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use std::sync::Arc;

/// Bytes of a form: the ids of every board there could be.
const FORM: usize = 1024 * 1024;
const PAGE: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data: blob:; media-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; sandbox allow-scripts allow-modals allow-popups allow-popups-to-escape-sandbox";
/// A board small in the owner's list. Its own scripts do not run there, only
/// the design's, which has the nonce.
const PREVIEW: &str = "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; img-src 'self' data: blob:; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'; sandbox allow-scripts";
/// The owner's list: no script, previews from here only, and forms that keep,
/// rename and delete.
const LIST: &str = "default-src 'none'; frame-src 'self'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

pub(super) async fn start(boards: &Arc<Boards>) {
    let mut server = boards.store.server();
    // The port of last time, so addresses in old chats go on working.
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", server.port)).await {
        Ok(listener) => Ok(listener),
        Err(_) => tokio::net::TcpListener::bind(("127.0.0.1", 0)).await,
    };
    let (listener, address) = match listener.and_then(|l| Ok((l.local_addr()?, l))) {
        Ok((address, listener)) => (listener, address),
        Err(error) => {
            eprintln!("boards cannot be shown: {error}");
            return;
        }
    };
    // Another program may have the port today: next time it is tried again,
    // for the addresses that are out there.
    if server.port == 0 {
        server.port = address.port();
        if let Err(error) = boards.store.keep_server(&server) {
            eprintln!("the boards' port was not kept: {error:#}");
        }
    }
    let _ = boards.address.set(address);
    let app = axum::Router::new()
        .fallback(answer)
        .with_state(boards.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    boards.tasks.lock().unwrap().push(task);
}

fn html(policy: &str, body: String) -> Response {
    with(policy, "text/html; charset=utf-8", body.into())
}

fn with(policy: &str, kind: &str, body: Body) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind.to_owned()),
            (header::CONTENT_SECURITY_POLICY, policy.to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
            (header::REFERRER_POLICY, "no-referrer".to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        body,
    )
        .into_response()
}

fn missing() -> Response {
    let body = "<!doctype html><title>Not here</title><p>There is no such board. It may have been deleted.";
    (StatusCode::NOT_FOUND, html(PAGE, body.into())).into_response()
}

async fn answer(State(boards): State<Arc<Boards>>, request: Request) -> Response {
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
    let preview = request.uri().query() == Some("preview");
    let form = if method == Method::POST {
        match axum::body::to_bytes(request.into_body(), FORM).await {
            Ok(form) => form,
            Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        }
    } else {
        Default::default()
    };
    tokio::task::spawn_blocking(move || route(&boards, &method, &path, preview, &form))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn route(boards: &Boards, method: &Method, path: &str, preview: bool, form: &[u8]) -> Response {
    let store = &boards.store;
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
        if let Some((act, id)) = rest.split_once('/').filter(|(act, _)| *act != "design") {
            if method != Method::POST {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            }
            let given = |name: &'static str| {
                url::form_urlencoded::parse(form)
                    .filter(move |(key, _)| key == name)
                    .map(|(_, value)| value.into_owned())
            };
            // One that is gone already needs no more: the list shows what is.
            let _ = match act {
                "keep" => store.keep(id, true),
                "release" => store.keep(id, false),
                "rename" => store.rename(id, &given("title").next().unwrap_or_default()),
                "delete" if !id.is_empty() => store.delete(id),
                "delete" => {
                    for id in given("id") {
                        let _ = store.delete(&id);
                    }
                    Ok(())
                }
                _ => return missing(),
            };
            return Redirect::to(&format!("/{first}/")).into_response();
        }
        return match rest {
            _ if !reading => StatusCode::METHOD_NOT_ALLOWED.into_response(),
            "" => html(
                LIST,
                page::all(
                    &boards.design.styles(),
                    &store
                        .list()
                        .into_iter()
                        .map(|board| (store.size(&board.id), board))
                        .collect::<Vec<_>>(),
                    boards.design.now().keep_for.days(),
                ),
            ),
            "design/" => html(PAGE, page::sample(&boards.design.styles())),
            _ => missing(),
        };
    }
    if !reading {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if rest.is_empty() {
        return match (store.get(first), store.content(first)) {
            (Ok(board), Ok(content)) => {
                let body = page::board(&boards.design.styles(), &board, &content);
                // A look at the list is no look at every board in it.
                if preview {
                    let nonce = uuid::Uuid::new_v4().simple().to_string();
                    // The first is the design's: it is in the head.
                    let body = body.replacen(page::NONCE, &nonce, 1);
                    return html(&PREVIEW.replace(page::NONCE, &nonce), body);
                }
                store.used(&board);
                html(PAGE, body)
            }
            _ => match store.gone(first) {
                Some(gone) => {
                    let body = page::gone(&boards.design.styles(), &gone);
                    (StatusCode::GONE, html(PAGE, body)).into_response()
                }
                None => missing(),
            },
        };
    }
    match store.picture(first, rest) {
        Some((bytes, kind)) => with(PAGE, kind, bytes.into()),
        None => missing(),
    }
}
