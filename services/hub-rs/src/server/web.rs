//! Browser assets contain no credentials. Only the remote entry page requires
//! operator authority; mobile startup and static library code are public.
use axum::{
    Router,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use std::collections::BTreeMap;
#[path = "m_next_assets.rs"]
mod m_next_assets;
#[derive(Clone)]
struct Web {
    auth: super::Credentials,
}
fn asset(body: &'static [u8], mime: &str, cache: &str) -> Response {
    let mut response = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, cache)],
        body,
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
}
async fn remote(
    State(state): State<Web>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
) -> Response {
    if !state.auth.operator(
        &headers,
        query.get("token").map(String::as_str).unwrap_or(""),
    ) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    asset(
        include_bytes!("../../assets/web/remote.html"),
        "text/html; charset=utf-8",
        "no-cache",
    )
}
fn mime(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}
/// `/m-next` without its slash: the client's relative module and asset URLs
/// (and its service worker's scope) are rooted at `/m-next/`.
async fn m_next_redirect(RawQuery(query): RawQuery) -> Response {
    let location = format!(
        "/m-next/{}",
        query.map(|q| format!("?{q}")).unwrap_or_default()
    );
    (
        StatusCode::PERMANENT_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response()
}

/// The native-aligned phone client (`assets/web/m-next`): ES modules and CSS
/// with no build step, compiled in like `/m`. Public, like `/m`: the shell
/// holds no credentials and every byte of data arrives over the
/// authenticated bus. Fonts are immutable; everything else revalidates by
/// ETag so a new hub ships a new client on the next load.
fn m_next(path: &str, headers: &HeaderMap) -> Response {
    let Some(index) = m_next_assets::ASSETS
        .iter()
        .position(|(name, _)| *name == path)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    static ETAGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let etags = ETAGS.get_or_init(|| {
        use sha2::Digest;
        m_next_assets::ASSETS
            .iter()
            .map(|(_, body)| {
                let digest = sha2::Sha256::digest(body);
                let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
                format!("\"{hex}\"")
            })
            .collect()
    });
    let etag = &etags[index];
    let cache = if path.starts_with("fonts/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|tag| tag.trim() == etag))
    {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag.as_str()),
                (header::CACHE_CONTROL, cache),
            ],
        )
            .into_response();
    }
    let body = m_next_assets::ASSETS[index].1;
    let mime = match path.rsplit('.').next().unwrap_or("") {
        "webmanifest" => "application/manifest+json; charset=utf-8",
        _ => mime(path),
    };
    let mut reply = asset(body, mime, cache);
    let headers = reply.headers_mut();
    headers.insert(header::ETAG, etag.parse().unwrap());
    if path == "index.html" {
        // Agent-authored HTML (response cards) is sanitized before it is
        // inserted; this is the second wall. Wake URLs are any https origin.
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data: blob:; font-src 'self'; connect-src 'self' ws: wss: https:; \
             worker-src 'self'; manifest-src 'self'; object-src 'none'; base-uri 'none'; \
             frame-ancestors 'none'"
                .parse()
                .unwrap(),
        );
    }
    reply
}

pub(crate) fn router(auth: super::Credentials) -> anyhow::Result<Router> {
    let state = Web { auth };
    let mut router =
        Router::new()
            .route("/remote", get(remote))
            .route(
                "/m",
                get(|| async {
                    asset(
                        include_bytes!("../../assets/web/mobile.html"),
                        "text/html; charset=utf-8",
                        "no-cache",
                    )
                }),
            )
            .route("/m-next", get(m_next_redirect))
            .route(
                "/m-next/",
                get(|headers: HeaderMap| async move { m_next("index.html", &headers) }),
            )
            .route(
                "/m-next/*path",
                get(|Path(path): Path<String>, headers: HeaderMap| async move {
                    m_next(&path, &headers)
                }),
            )
            .route(
                "/manifest.webmanifest",
                get(|| async {
                    asset(
                        include_bytes!("../../assets/web/manifest.webmanifest"),
                        "application/manifest+json; charset=utf-8",
                        "no-cache",
                    )
                }),
            )
            .route(
                "/sw.js",
                get(|| async {
                    let mut response = asset(
                        include_bytes!("../../assets/web/sw.js"),
                        "text/javascript; charset=utf-8",
                        "no-cache",
                    );
                    response
                        .headers_mut()
                        .insert("service-worker-allowed", "/".parse().unwrap());
                    response
                }),
            );
    macro_rules! public {
        ($route:literal,$file:literal,$mime:literal) => {
            router = router.route(
                $route,
                get(|| async {
                    asset(
                        include_bytes!(concat!("../../assets/web/", $file)),
                        $mime,
                        "public, max-age=86400",
                    )
                }),
            );
        };
    }
    public!("/icon-192.png", "icon-192.png", "image/png");
    public!("/icon-512.png", "icon-512.png", "image/png");
    public!(
        "/icon-maskable-512.png",
        "icon-maskable-512.png",
        "image/png"
    );
    public!("/apple-touch-icon.png", "apple-touch-icon.png", "image/png");
    public!(
        "/xterm.js",
        "xterm.js",
        "application/javascript; charset=utf-8"
    );
    public!("/xterm.css", "xterm.css", "text/css; charset=utf-8");
    public!(
        "/addon-fit.js",
        "addon-fit.js",
        "application/javascript; charset=utf-8"
    );
    Ok(router.with_state(state))
}
