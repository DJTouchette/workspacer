//! Browser assets contain no credentials. Only the remote entry page requires
//! operator authority; mobile startup and static library code are public.
//! `/auth/pair` turns a pairing code into a device session cookie (see
//! `session.rs`); a page URL still carrying `?token=` is moved to its clean
//! URL before anything is served.
use super::{
    device,
    session::{self, Auth, Tls},
};
use axum::{
    Extension, Router,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
#[path = "m_next_assets.rs"]
mod m_next_assets;
type Web = Auth;
/// What each /m-next file is served with, worked out once for the whole
/// table: its ETag and, for text, a gzip copy.
struct Prepared {
    etag: String,
    gzip: Option<Vec<u8>>,
}

fn prepared() -> &'static [Prepared] {
    static TABLE: std::sync::OnceLock<Vec<Prepared>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        m_next_assets::ASSETS
            .iter()
            .map(|(path, body)| prepare(body, m_next_mime(path)))
            .collect()
    })
}

fn prepare(body: &[u8], mime: &str) -> Prepared {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(body);
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    Prepared {
        etag: format!("\"{hex}\""),
        gzip: compressible(mime).then(|| gzip(body)).flatten(),
    }
}

/// `body` for this request: nothing when the browser holds it already, else
/// gzipped when it takes that. The caller adds the remaining headers.
fn encoded(prepared: &'static Prepared, body: &'static [u8], request: &HeaderMap) -> Response {
    let held = request
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|tag| tag.trim().trim_start_matches("W/") == prepared.etag)
        });
    let packed = prepared.gzip.as_deref().filter(|_| accepts_gzip(request));
    let mut reply = if held {
        StatusCode::NOT_MODIFIED.into_response()
    } else if let Some(packed) = packed {
        let mut reply = (StatusCode::OK, packed).into_response();
        reply
            .headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        reply
    } else {
        (StatusCode::OK, body).into_response()
    };
    if prepared.gzip.is_some() {
        reply
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
    reply
}

/// Text formats worth compressing; images and woff2 already are.
fn compressible(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime.starts_with("application/javascript")
        || mime.starts_with("application/json")
        || mime.starts_with("application/manifest+json")
        || mime.starts_with("image/svg+xml")
}

fn gzip(body: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write;
    if body.len() < 1024 {
        return None;
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(body).ok()?;
    let packed = encoder.finish().ok()?;
    (packed.len() + 256 < body.len()).then_some(packed)
}

/// `Accept-Encoding` names gzip (or `*`) without `q=0`.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|item| {
            let mut parts = item.split(';');
            let name = parts.next().unwrap_or("").trim();
            let refused = parts.any(|p| {
                p.trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            (name.eq_ignore_ascii_case("gzip") || name == "*") && !refused
        })
}

/// The validator and gzip copy of one compiled-in file, worked out once. Every
/// `body` is `include_bytes!` data, so its address names it for good.
fn prepared_file(body: &'static [u8], mime: &str) -> &'static Prepared {
    static FILES: std::sync::Mutex<std::collections::BTreeMap<(usize, usize), &'static Prepared>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files
        .entry((body.as_ptr() as usize, body.len()))
        .or_insert_with(|| Box::leak(Box::new(prepare(body, mime))))
}

/// One of the older pages' files, sent like `/m-next`'s: gzipped when the
/// browser takes it, and a bodyless 304 for the copy it already holds.
fn asset(body: &'static [u8], mime: &str, cache: &str, request: &HeaderMap) -> Response {
    let prepared = prepared_file(body, mime);
    let etag = prepared.etag.as_str();
    let mut response = encoded(prepared, body, request);
    let out = response.headers_mut();
    out.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    out.insert(header::CACHE_CONTROL, cache.parse().unwrap());
    out.insert(header::ETAG, etag.parse().unwrap());
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    if mime.starts_with("text/html") {
        // A page URL is never sent on as a Referer, whatever it carried.
        response
            .headers_mut()
            .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    }
    response
}
async fn remote(
    State(state): State<Web>,
    tls: Option<Extension<Tls>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(moved) = session::legacy_link(
        &state,
        "/remote",
        "/remote",
        query.as_deref(),
        &headers,
        tls.is_some(),
    )
    .await
    {
        return moved;
    }
    if !state.operator(&headers, tls.is_some()) {
        // Not (yet) an operator in this browser: the small pairing page,
        // which redeems a `#pair=` code or `#token=` from the address bar
        // and comes back here. Still a 401 for anything but a person.
        let mut page = asset(
            include_bytes!("../../assets/web/pair.html"),
            "text/html; charset=utf-8",
            "no-store",
            // Its status is not 200: never answered from a held copy.
            &HeaderMap::new(),
        );
        *page.status_mut() = StatusCode::UNAUTHORIZED;
        return page;
    }
    asset(
        include_bytes!("../../assets/web/remote.html"),
        "text/html; charset=utf-8",
        "no-cache",
        &headers,
    )
}
/// `/m`, the phone client's shell. Public: an installed app launches it with
/// no credential in hand and the page authenticates the bus by cookie.
async fn mobile(
    State(state): State<Web>,
    tls: Option<Extension<Tls>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(moved) = session::legacy_link(
        &state,
        "/m",
        "/m",
        query.as_deref(),
        &headers,
        tls.is_some(),
    )
    .await
    {
        return moved;
    }
    asset(
        include_bytes!("../../assets/web/mobile.html"),
        "text/html; charset=utf-8",
        "no-cache",
        &headers,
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
async fn m_next_redirect(
    State(state): State<Web>,
    tls: Option<Extension<Tls>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(moved) = session::legacy_link(
        &state,
        "/m-next",
        "/m-next/",
        query.as_deref(),
        &headers,
        tls.is_some(),
    )
    .await
    {
        return moved;
    }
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
/// bundled by `scripts/check-mobile-next-assets.mjs --write`, compiled in. Public, like `/m`: the shell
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
    let cache = if path.starts_with("fonts/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let prepared = &prepared()[index];
    let etag = prepared.etag.as_str();
    // The client is usually reached over a tailnet, where bytes and round
    // trips are what a load costs: text goes out gzipped when the browser
    // takes it, and a matching If-None-Match gets a bodyless 304.
    let mut reply = encoded(prepared, m_next_assets::ASSETS[index].1, headers);
    let out = reply.headers_mut();
    out.insert(header::CONTENT_TYPE, m_next_mime(path).parse().unwrap());
    out.insert(header::CACHE_CONTROL, cache.parse().unwrap());
    out.insert(header::ETAG, etag.parse().unwrap());
    out.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    if path == "index.html" && reply.status() == StatusCode::OK {
        reply
            .headers_mut()
            .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
        // Agent-authored HTML (response cards) is sanitized before it is
        // inserted; this is the second wall. Wake URLs are any https origin.
        reply.headers_mut().insert(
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

fn m_next_mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "webmanifest" => "application/manifest+json; charset=utf-8",
        _ => mime(path),
    }
}

/// `/m-next/`, the native-aligned phone client's shell; public like `/m`.
async fn m_next_index(
    State(state): State<Web>,
    tls: Option<Extension<Tls>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(moved) = session::legacy_link(
        &state,
        "/m-next/",
        "/m-next/",
        query.as_deref(),
        &headers,
        tls.is_some(),
    )
    .await
    {
        return moved;
    }
    m_next("index.html", &headers)
}

pub(crate) fn router(auth: Auth) -> anyhow::Result<Router> {
    let state = auth;
    let mut router =
        Router::new()
            .route("/remote", get(remote))
            .route("/m", get(mobile))
            .route(
                "/auth/pair",
                get(session::status)
                    .post(session::pair)
                    .delete(session::sign_out),
            )
            .route("/auth/device", get(device::challenge).post(device::pair))
            .route("/auth/device/forget", axum::routing::post(device::forget))
            .route("/m-next", get(m_next_redirect))
            .route("/m-next/", get(m_next_index))
            .route(
                "/m-next/*path",
                get(|Path(path): Path<String>, headers: HeaderMap| async move {
                    m_next(&path, &headers)
                }),
            )
            .route(
                "/manifest.webmanifest",
                get(|headers: HeaderMap| async move {
                    asset(
                        include_bytes!("../../assets/web/manifest.webmanifest"),
                        "application/manifest+json; charset=utf-8",
                        "no-cache",
                        &headers,
                    )
                }),
            )
            .route(
                "/sw.js",
                get(|headers: HeaderMap| async move {
                    let mut response = asset(
                        include_bytes!("../../assets/web/sw.js"),
                        "text/javascript; charset=utf-8",
                        "no-cache",
                        &headers,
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
                get(|headers: HeaderMap| async move {
                    asset(
                        include_bytes!(concat!("../../assets/web/", $file)),
                        $mime,
                        "public, max-age=86400",
                        &headers,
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
