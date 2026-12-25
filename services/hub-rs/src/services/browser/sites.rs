//! Which addresses the browser may open, and what the user answered.
//!
//! [`judge`] sorts an address into open, ask, or never. Chromium itself is
//! told the same about this hub's own ports ([`resolver_rules`]), so that no
//! page reaches them by a script, a WebSocket or a worker either.
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};
use url::{Host, Url};

/// What may happen with an address as a top-level page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// A page of this machine, or one with no Site.
    Open,
    /// The user decides about this Site.
    Ask(String),
    /// Never loaded, and why.
    Never(String),
}

/// This hub's own listeners, and the addresses of this machine.
#[derive(Clone, Debug, Default)]
pub(super) struct Own {
    pub ports: Vec<u16>,
    pub addresses: Vec<IpAddr>,
}

/// Ports so common that refusing them everywhere would refuse the web, when
/// this hub listens on one. Of these only this machine's are refused.
fn common(port: u16) -> bool {
    matches!(port, 80 | 443 | 8080 | 8443)
}

/// The IPv4 address an IPv6 one stands for (`::ffff:127.0.0.1`).
fn plain(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(address, IpAddr::V4),
        v4 => v4,
    }
}

fn link_local(address: IpAddr) -> bool {
    match plain(address) {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    }
}

/// The host as an address, when it is one. `Url` has already read every
/// spelling (decimal, hexadecimal, octal, short) into the plain form.
fn address(url: &Url) -> Option<IpAddr> {
    match url.host()? {
        Host::Ipv4(v4) => Some(IpAddr::V4(v4)),
        Host::Ipv6(v6) => Some(plain(IpAddr::V6(v6))),
        Host::Domain(name) => name.trim_end_matches('.').parse().ok().map(plain),
    }
}

fn loopback(url: &Url) -> bool {
    match address(url) {
        Some(address) => address.is_loopback(),
        None => url.host_str().is_some_and(|name| {
            let name = name.trim_end_matches('.');
            name == "localhost" || name.ends_with(".localhost")
        }),
    }
}

/// This machine by any address: loopback, the unspecified address (which
/// connects to loopback) and its network addresses.
fn this_machine(url: &Url, own: &Own) -> bool {
    loopback(url)
        || address(url).is_some_and(|address| {
            address.is_unspecified() || own.addresses.iter().any(|own| plain(*own) == address)
        })
}

/// Names cloud metadata answers to besides its link-local address.
fn metadata(url: &Url) -> bool {
    url.host_str().is_some_and(|name| {
        let name = name.trim_end_matches('.');
        name == "metadata.google.internal" || name == "instance-data"
    })
}

/// `scheme://host[:port]`, which the user allows or refuses.
fn site(url: &Url) -> String {
    let mut plain = url.clone();
    if let Some(name) = url.domain().filter(|name| name.ends_with('.')) {
        let name = name.trim_end_matches('.').to_owned();
        let _ = plain.set_host(Some(&name));
    }
    plain.origin().ascii_serialization()
}

pub(super) fn judge(url: &Url, own: &Own) -> Verdict {
    match url.scheme() {
        "http" | "https" => {}
        "about" if url.path() == "blank" => return Verdict::Open,
        "data" => return Verdict::Open,
        // A blob belongs to the page that made it.
        "blob" => {
            return match Url::parse(url.path()) {
                Ok(inner) if matches!(inner.scheme(), "http" | "https") => judge(&inner, own),
                _ => Verdict::Open,
            };
        }
        scheme => {
            return Verdict::Never(format!(
                "The built-in browser opens http and https pages only, not {scheme}: addresses."
            ));
        }
    }
    if url
        .host_str()
        .is_none_or(|host| host.trim_matches('.').is_empty())
    {
        return Verdict::Never("That address has no host name.".into());
    }
    if address(url).is_some_and(link_local) || metadata(url) {
        return Verdict::Never(format!(
            "{} is a link-local address, where cloud machines keep credentials, so the built-in browser never opens it.",
            url.host_str().unwrap_or_default()
        ));
    }
    if let Some(port) = url.port_or_known_default()
        && own.ports.contains(&port)
        && (this_machine(url, own) || !common(port))
    {
        return Verdict::Never(format!(
            "Port {port} is Workspacer's own, so the built-in browser never opens it. Run the page's server on another port."
        ));
    }
    if loopback(url) {
        Verdict::Open
    } else {
        Verdict::Ask(site(url))
    }
}

/// `judge` for anything else a page loads: only what is never loaded counts.
pub(super) fn never(url: &str, own: &Own) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https") && matches!(judge(&url, own), Verdict::Never(_))
}

/// `--host-resolver-rules` that fail every connection to this hub's own ports
/// and to link-local addresses, whatever opens it: Chromium applies them to
/// each host it connects to, addresses included.
pub(super) fn resolver_rules(own: &Own) -> String {
    let mut rules = Vec::new();
    for port in &own.ports {
        if !common(*port) {
            rules.push(format!("MAP *:{port} ~NOTFOUND"));
            continue;
        }
        let machine = own.addresses.iter().map(|address| match address {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        });
        for host in [
            "localhost",
            "*.localhost",
            "127.*",
            "0.0.0.0",
            "[::1]",
            "[::]",
        ]
        .map(str::to_owned)
        .into_iter()
        .chain(machine)
        {
            rules.push(format!("MAP {host}:{port} ~NOTFOUND"));
        }
    }
    rules.push("MAP 169.254.* ~NOTFOUND".into());
    for start in ["fe8", "fe9", "fea", "feb"] {
        rules.push(format!("MAP {start}?:*:* ~NOTFOUND"));
    }
    rules.join(",")
}

/// An address as a person types it: `localhost:3000`, `example.com/docs`, or
/// a whole URL.
pub(super) fn parse(typed: &str) -> Result<Url> {
    const KNOWN: [&str; 9] = [
        "about:",
        "data:",
        "blob:",
        "file:",
        "javascript:",
        "view-source:",
        "chrome:",
        "mailto:",
        "ftp:",
    ];
    let typed = typed.trim();
    let bad =
        || anyhow!("That is not an address. Use one such as http://localhost:3000 or example.com.");
    if typed.is_empty() {
        bail!("Say which address to open, such as http://localhost:3000.");
    }
    let lower = typed.to_ascii_lowercase();
    let schemed = lower
        .split_once("://")
        .is_some_and(|(scheme, _)| !scheme.contains(['/', '?', '#', '.', ':']));
    if schemed || KNOWN.iter().any(|scheme| lower.starts_with(scheme)) {
        return Url::parse(typed).map_err(|_| bad());
    }
    let host = typed.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(bad());
    }
    let url = Url::parse(&format!("http://{typed}")).map_err(|_| bad())?;
    let named = url.host_str().unwrap_or_default();
    if address(&url).is_none() && !loopback(&url) {
        if !named.contains('.') && url.port().is_none() {
            return Err(bad());
        }
        // A public name is served over https; a development server on a
        // port of the local network is not.
        if url.port().is_none() {
            return Url::parse(&format!("https://{typed}")).map_err(|_| bad());
        }
    }
    Ok(url)
}

/// An address for people to read: no user name or password in it, and cut.
pub(super) fn shown(url: &str) -> String {
    let mut text = match Url::parse(url) {
        Ok(mut parsed) if !parsed.username().is_empty() || parsed.password().is_some() => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.to_string()
        }
        _ => url.to_owned(),
    };
    if let Some((end, _)) = text.char_indices().nth(2_000) {
        text.truncate(end);
        text.push('…');
    }
    text
}

/// This machine's network addresses.
pub(super) fn machine_addresses() -> Vec<IpAddr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|interface| interface.ip())
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
        .collect()
}

/// Remembered answers, in `<config>/browser-sites.json`. In memory only on a
/// hub with no config folder.
pub(super) struct Store {
    path: Option<PathBuf>,
    answers: Mutex<BTreeMap<String, bool>>,
}

impl Store {
    pub(super) fn open(path: Option<PathBuf>) -> Self {
        let answers = path
            .as_ref()
            .and_then(|path| match std::fs::read(path) {
                Ok(bytes) => Some((path, bytes)),
                Err(_) => None,
            })
            .and_then(|(path, bytes)| {
                let document: Value = serde_json::from_slice(&bytes)
                    .inspect_err(|error| {
                        // Every site then asks again, which is safe.
                        eprintln!("{} cannot be read: {error}", path.display())
                    })
                    .ok()?;
                Some(
                    document["sites"]
                        .as_object()?
                        .iter()
                        .filter_map(|(site, allowed)| Some((site.clone(), allowed.as_bool()?)))
                        .collect(),
                )
            })
            .unwrap_or_default();
        Self {
            path,
            answers: Mutex::new(answers),
        }
    }

    pub(super) fn answer(&self, site: &str) -> Option<bool> {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.get(site).copied()
    }

    pub(super) fn list(&self) -> Value {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers
            .iter()
            .map(|(site, allowed)| json!({"site": site, "allowed": allowed}))
            .collect()
    }

    /// Remember an answer, or forget it with `None`. Kept in memory only when
    /// the file could be written.
    pub(super) fn set(&self, site: &str, allowed: Option<bool>) -> Result<()> {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = answers.clone();
        match allowed {
            Some(allowed) => {
                next.insert(site.to_owned(), allowed);
            }
            None => {
                next.remove(site);
            }
        }
        if next == *answers {
            return Ok(());
        }
        if let Some(path) = &self.path {
            crate::services::platform::atomic_json(
                path,
                &json!({"version": 1, "sites": next}),
                true,
            )?;
        }
        *answers = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> Own {
        Own {
            ports: vec![7895, 7891],
            addresses: vec!["192.168.1.20".parse().unwrap()],
        }
    }
    fn verdict(url: &str) -> Verdict {
        judge(&Url::parse(url).unwrap(), &own())
    }
    #[track_caller]
    fn assert_open(url: &str) {
        assert_eq!(verdict(url), Verdict::Open, "{url}");
    }
    #[track_caller]
    fn assert_never(url: &str) {
        assert!(matches!(verdict(url), Verdict::Never(_)), "{url}");
    }
    #[track_caller]
    fn assert_asks(url: &str, site: &str) {
        assert_eq!(verdict(url), Verdict::Ask(site.into()), "{url}");
    }

    #[test]
    fn loopback_in_every_spelling_is_open() {
        for url in [
            "http://localhost:3000/a?b#c",
            "https://LOCALHOST/",
            "http://localhost./",
            "http://app.localhost:5173/",
            "http://a.b.localhost./",
            "http://127.0.0.1:8000/",
            "http://127.9.8.7/",
            "http://127.1/",
            "http://2130706433/",
            "http://0x7f000001/",
            "http://0x7f.1/",
            "http://0177.0.0.1/",
            "http://127.0.0.1./",
            "http://[::1]:3000/",
            "http://[0:0:0:0:0:0:0:1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:7f00:1]/",
            "http://user:secret@localhost:3000/",
            "about:blank",
            "data:text/html,<p>hi",
            "blob:http://localhost:3000/0b1c",
            "blob:null/0b1c",
        ] {
            assert_open(url);
        }
    }

    #[test]
    fn other_sites_ask_by_their_origin() {
        assert_asks("https://example.com/a", "https://example.com");
        assert_asks("https://example.com:443/a", "https://example.com");
        assert_asks("http://Example.COM.:8000/", "http://example.com:8000");
        assert_asks("http://10.0.0.5:3000/", "http://10.0.0.5:3000");
        // What only looks like loopback.
        assert_asks("http://localhost@evil.example/", "http://evil.example");
        assert_asks("http://127.0.0.1:80@evil.example/", "http://evil.example");
        assert_asks(
            "http://localhost.evil.example/",
            "http://localhost.evil.example",
        );
        assert_asks("http://127.0.0.1.nip.io/", "http://127.0.0.1.nip.io");
        assert_asks("http://notlocalhost/", "http://notlocalhost");
        assert_asks("http://evil.example\\@localhost/", "http://evil.example");
        assert_asks("http://128.0.0.1/", "http://128.0.0.1");
        assert_asks("http://0.0.0.0:3000/", "http://0.0.0.0:3000");
        assert_asks("http://[2001:db8::1]/", "http://[2001:db8::1]");
        assert_asks("blob:https://example.com/0b1c", "https://example.com");
    }

    #[test]
    fn the_hubs_own_ports_and_link_local_addresses_never_open() {
        for url in [
            "http://localhost:7895/",
            "http://127.0.0.1:7891/sessions",
            "http://x.localhost:7891/",
            "http://localhost.:7891/",
            "http://[::1]:7895/",
            "http://[::ffff:127.0.0.1]:7895/",
            "http://2130706433:7895/",
            "http://0.0.0.0:7895/",
            "http://[::]:7895/",
            "http://192.168.1.20:7895/",
            // Another machine's would fail in Chromium, so say it here.
            "http://rebound.example:7895/",
            "blob:http://localhost:7895/0b1c",
            "http://169.254.169.254/latest/meta-data",
            "http://2852039166/",
            "http://0xa9fea9fe/",
            "http://0251.0376.0251.0376/",
            "http://169.254.169.254./",
            "http://[::ffff:169.254.169.254]/",
            "http://[fe80::1]/",
            "http://[febf::1]/",
            "http://metadata.google.internal./",
        ] {
            assert_never(url);
        }
        assert!(never("http://127.0.0.1:7891/x.js", &own()));
        assert!(!never("https://cdn.example/x.js", &own()));
        assert!(!never("data:image/png;base64,AA", &own()));
    }

    #[test]
    fn a_hub_on_a_common_port_blocks_only_this_machines() {
        let own = Own {
            ports: vec![443],
            addresses: vec!["192.168.1.20".parse().unwrap()],
        };
        let judge = |url: &str| judge(&Url::parse(url).unwrap(), &own);
        assert!(matches!(judge("https://localhost/"), Verdict::Never(_)));
        assert!(matches!(judge("https://192.168.1.20/"), Verdict::Never(_)));
        assert_eq!(
            judge("https://example.com/"),
            Verdict::Ask("https://example.com".into())
        );
        let rules = resolver_rules(&own);
        assert!(rules.contains("MAP 127.*:443 ~NOTFOUND"), "{rules}");
        assert!(rules.contains("MAP 192.168.1.20:443 ~NOTFOUND"), "{rules}");
        assert!(!rules.contains("MAP *:443"), "{rules}");
    }

    #[test]
    fn other_schemes_never_open() {
        for url in [
            "file:///etc/passwd",
            "chrome://version",
            "chrome-extension://abc/x.html",
            "devtools://devtools/bundled/inspector.html",
            "javascript:alert(1)",
            "view-source:http://localhost/",
            "about:config",
            "about:srcdoc",
            "filesystem:http://localhost/x",
            "ftp://localhost/",
            "ws://localhost/",
            "mailto:a@b.example",
        ] {
            assert_never(url);
        }
    }

    #[test]
    fn typed_addresses_become_urls() {
        for (typed, url) in [
            ("localhost:3000", "http://localhost:3000/"),
            (" localhost:3000/a b ", "http://localhost:3000/a%20b"),
            ("127.0.0.1:8000/x", "http://127.0.0.1:8000/x"),
            ("app.localhost", "http://app.localhost/"),
            ("[::1]:3000", "http://[::1]:3000/"),
            ("example.com", "https://example.com/"),
            (
                "example.com/a?u=http://x",
                "https://example.com/a?u=http://x",
            ),
            ("devbox:3000", "http://devbox:3000/"),
            ("HTTP://Example.com", "http://example.com/"),
            ("about:blank", "about:blank"),
        ] {
            assert_eq!(parse(typed).unwrap().as_str(), url, "{typed}");
        }
        for typed in ["", "  ", "hello", "how do I", "http://", "/etc/passwd"] {
            assert!(parse(typed).is_err(), "{typed}");
        }
        assert!(matches!(
            judge(&parse("javascript:alert(1)").unwrap(), &own()),
            Verdict::Never(_)
        ));
    }

    #[test]
    fn a_shown_address_has_no_password() {
        assert_eq!(
            shown("http://me:hunter2@localhost:3000/x"),
            "http://localhost:3000/x"
        );
        assert!(shown(&format!("http://a/{}", "x".repeat(9_000))).len() < 2_100);
    }

    #[test]
    fn answers_are_kept_and_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("browser-sites.json");
        let store = Store::open(Some(path.clone()));
        store.set("https://a.example", Some(true)).unwrap();
        store.set("https://b.example", Some(false)).unwrap();
        let again = Store::open(Some(path.clone()));
        assert_eq!(again.answer("https://a.example"), Some(true));
        assert_eq!(again.answer("https://b.example"), Some(false));
        assert_eq!(again.answer("https://c.example"), None);
        again.set("https://a.example", None).unwrap();
        assert_eq!(
            Store::open(Some(path.clone())).list(),
            json!([{"site": "https://b.example", "allowed": false}])
        );
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(Store::open(Some(path)).list(), json!([]));
    }
}
