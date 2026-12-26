//! What the address field makes of what was typed.
use url::{Host, Url};

/// The page to open for `typed`, or `None` when nothing was typed:
/// an address as it is, this machine's own names over `http`, other hosts
/// over `https`, and anything else as a search.
pub fn resolve(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    // `:3000` is that port on this machine.
    if let Some(rest) = typed.strip_prefix(':') {
        let port = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if port.parse::<u16>().is_ok() {
            return Some(format!("http://localhost{typed}"));
        }
    }
    if typed == "about:blank" {
        return Some(typed.to_owned());
    }
    if let Some((scheme, _)) = typed.split_once("://")
        && !scheme.is_empty()
        && scheme.chars().all(|c| c.is_ascii_alphanumeric())
        && let Ok(url) = Url::parse(typed)
    {
        // The hub decides which schemes load, and says why one does not.
        return Some(url.to_string());
    }
    if typed.chars().any(char::is_whitespace) {
        return Some(search(typed));
    }
    let Ok(guess) = Url::parse(&format!("http://{typed}")) else {
        return Some(search(typed));
    };
    let named_port = guess.port().is_some() || {
        let host = typed.split(['/', '?', '#']).next().unwrap_or_default();
        host.rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok())
    };
    let (host, local) = match guess.host() {
        Some(Host::Domain(name)) => {
            let local = name == "localhost" || name.ends_with(".localhost");
            // `example.com`, `box:8080` or `box/path`; a bare word is a search.
            let host = local || name.contains('.') && !name.ends_with('.') || named_port;
            (host, local)
        }
        // `3.14` parses as an address; only four numbers are meant as one.
        Some(Host::Ipv4(ip)) => (typed.starts_with(&ip.to_string()), ip.is_loopback()),
        Some(Host::Ipv6(ip)) => (true, ip.is_loopback()),
        None => (false, false),
    };
    // `me@example.com` is somebody's mail, not a page.
    if !host || !guess.username().is_empty() {
        return Some(search(typed));
    }
    if local {
        return Some(guess.to_string());
    }
    Url::parse(&format!("https://{typed}"))
        .ok()
        .map(|url| url.to_string())
}

fn search(words: &str) -> String {
    let mut url = Url::parse("https://duckduckgo.com/").expect("a fixed address");
    url.query_pairs_mut().append_pair("q", words);
    url.to_string()
}

/// How an address reads in the field: an empty page has none.
pub fn shown(url: &str) -> &str {
    if url == "about:blank" { "" } else { url }
}

/// A board, or the list of them: the hub serves these on this machine, each
/// under 32 digits that say nothing to a reader (`docs/architecture/boards.md`).
pub fn is_board(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        let id = url.path().trim_matches('/');
        url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && id.len() == 32
            && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_is_told_by_its_address() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(is_board(&format!("http://127.0.0.1:4000/{id}/")));
        for other in [
            format!("http://127.0.0.1:4000/{id}/img-1.png"),
            format!("http://example.com/{id}/"),
            "http://127.0.0.1:4000/".to_owned(),
            "about:blank".to_owned(),
        ] {
            assert!(!is_board(&other), "{other}");
        }
    }

    #[test]
    fn addresses_and_words() {
        for (typed, opens) in [
            ("localhost:3000", "http://localhost:3000/"),
            ("localhost", "http://localhost/"),
            (
                "app.localhost:3000/a?b=1",
                "http://app.localhost:3000/a?b=1",
            ),
            (":3000", "http://localhost:3000"),
            (":3000/login", "http://localhost:3000/login"),
            ("127.0.0.1:8080", "http://127.0.0.1:8080/"),
            ("[::1]:8080", "http://[::1]:8080/"),
            ("example.com", "https://example.com/"),
            ("example.com:8443/x", "https://example.com:8443/x"),
            ("192.168.1.4", "https://192.168.1.4/"),
            ("devbox:5173", "https://devbox:5173/"),
            ("http://example.com", "http://example.com/"),
            ("https://example.com/a b", "https://example.com/a%20b"),
            ("about:blank", "about:blank"),
            ("gpui", "https://duckduckgo.com/?q=gpui"),
            ("3.14", "https://duckduckgo.com/?q=3.14"),
            ("what is rust", "https://duckduckgo.com/?q=what+is+rust"),
            ("a & b = c?", "https://duckduckgo.com/?q=a+%26+b+%3D+c%3F"),
            (
                "me@example.com",
                "https://duckduckgo.com/?q=me%40example.com",
            ),
            (": 3000", "https://duckduckgo.com/?q=%3A+3000"),
        ] {
            assert_eq!(resolve(typed).as_deref(), Some(opens), "{typed}");
            assert_eq!(resolve(&format!("  {typed} ")).as_deref(), Some(opens));
        }
        assert_eq!(resolve("  "), None);
    }
}
