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
/// What a compiled-in file is served with, worked out once per file: its
/// ETag and, for text, a gzip copy. Every asset is a fixed `include_bytes!`
/// table entry, so the leaked set is bounded by the binary.
struct Prepared {
    etag: String,
    gzip: Option<&'static [u8]>,
}

fn prepared(body: &'static [u8], mime: &str) -> &'static Prepared {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static TABLE: OnceLock<Mutex<HashMap<(usize, usize), &'static Prepared>>> = OnceLock::new();
    let key = (body.as_ptr() as usize, body.len());
    let mut table = TABLE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    table.entry(key).or_insert_with(|| {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(body);
        let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        Box::leak(Box::new(Prepared {
            etag: format!("\"{hex}\""),
            gzip: compressible(mime)
                .then(|| gzip(body))
                .flatten()
                .map(|bytes| &*Box::leak(bytes.into_boxed_slice())),
        }))
    })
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

/// Serve a compiled-in file. The hub is usually reached over a tailnet,
/// where bytes and round trips are what a page load costs: text goes out
/// gzipped when the client takes it, and a matching `If-None-Match` gets a
/// bodyless 304 instead of the file again.
fn asset(headers: &HeaderMap, body: &'static [u8], mime: &str, cache: &str) -> Response {
    let prepared = prepared(body, mime);
    let etag = prepared.etag.as_str();
    let mut reply = if headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|tag| tag.trim().trim_start_matches("W/") == etag)
        }) {
        StatusCode::NOT_MODIFIED.into_response()
    } else if let Some(packed) = prepared.gzip.filter(|_| accepts_gzip(headers)) {
        let mut reply = (StatusCode::OK, packed).into_response();
        reply
            .headers_mut()
            .insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        reply
    } else {
        (StatusCode::OK, body).into_response()
    };
    let out = reply.headers_mut();
    out.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    out.insert(header::CACHE_CONTROL, cache.parse().unwrap());
    out.insert(header::ETAG, etag.parse().unwrap());
    if prepared.gzip.is_some() {
        out.insert(header::VARY, "accept-encoding".parse().unwrap());
    }
    out.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    reply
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
        &headers,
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
    let cache = if path.starts_with("fonts/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let body = m_next_assets::ASSETS[index].1;
    let mime = match path.rsplit('.').next().unwrap_or("") {
        "webmanifest" => "application/manifest+json; charset=utf-8",
        _ => mime(path),
    };
    let mut reply = asset(headers, body, mime, cache);
    if path == "index.html" && reply.status() == StatusCode::OK {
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

pub(crate) fn router(auth: super::Credentials) -> anyhow::Result<Router> {
    let state = Web { auth };
    let mut router =
        Router::new()
            .route("/remote", get(remote))
            .route(
                "/m",
                get(|headers: HeaderMap| async move {
                    asset(
                        &headers,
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
                get(|headers: HeaderMap| async move {
                    asset(
                        &headers,
                        include_bytes!("../../assets/web/manifest.webmanifest"),
                        "application/manifest+json; charset=utf-8",
                        "no-cache",
                    )
                }),
            )
            .route(
                "/sw.js",
                get(|headers: HeaderMap| async move {
                    let mut response = asset(
                        &headers,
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
                get(|headers: HeaderMap| async move {
                    asset(
                        &headers,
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
