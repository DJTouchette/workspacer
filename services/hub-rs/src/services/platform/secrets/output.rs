//! Masking secrets in the output of a program: a build's log, on its way to
//! an agent.
//!
//! A log holds what notes do not: dumped environments, settings in every
//! format, command lines. Anything named like a secret is masked here unless
//! it is certainly not one, and so is what looks like a key without a name.
//! Lines stay lines.
use super::{
    ORDINARY, identifier, known_token, login_values, mixed, named_values, placeholder, random,
    span, url_passwords, words,
};
use regex::Regex;
use std::{ops::Range, sync::OnceLock};

const MASK: &str = "[redacted]";

/// `text` with private keys masked, line for line: as many as there were. Of
/// one cut in half, or a mere mention, the lines that look like a key's.
pub(crate) fn mask_keys(text: &str) -> String {
    static WHOLE: OnceLock<Regex> = OnceLock::new();
    static CUT: OnceLock<Regex> = OnceLock::new();
    let whole = WHOLE.get_or_init(|| {
        Regex::new(
            r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----",
        )
        .unwrap()
    });
    let cut = CUT.get_or_init(|| {
        let line = r"(?:[^\n]*[A-Za-z0-9+/=]{16,}[^\n]*|[ \t]*[A-Za-z0-9+/=]*[ \t]*)";
        Regex::new(&format!(
            r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----[^\n]*(?:\n{line}$)*|(?:^{line}\n)*[^\n]*-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----"
        )
        .replace('$', "(?m:$)")
        .replace("(?:^", "(?:(?m:^)"))
        .unwrap()
    });
    let lines = |found: &regex::Captures<'_>| {
        let count = found[0].matches('\n').count();
        format!("[redacted private key]{}", "\n".repeat(count))
    };
    let text = whole.replace_all(text, lines);
    cut.replace_all(&text, lines).into_owned()
}

pub(crate) fn mask_output(text: &str) -> String {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    let text = known_token()
        .replace_all(&mask_keys(text), MASK)
        .into_owned();
    let header = HEADER.get_or_init(|| {
        Regex::new(
            r#"(?i)\b((?:proxy-)?authorization|(?:set-)?cookie)(\\*["']?[ \t]*[:=][ \t]*)[^\r\n]+"#,
        )
        .unwrap()
    });
    let text = header.replace_all(&text, "$1$2[redacted]").into_owned();
    let mut secrets = url_passwords(&text);
    // A name and its value can be on two lines.
    secrets.extend(named_values(&text).into_iter().filter(|range| {
        // How many tokens, not which; and an expression in code.
        let mut from = range.start.saturating_sub(200);
        while !text.is_char_boundary(from) {
            from += 1;
        }
        let before = text[from..range.start].rsplit('\n').next();
        let before = before.unwrap_or_default();
        let value = &text[range.clone()];
        let number = value.bytes().all(|b| b.is_ascii_digit());
        !(number && before.to_ascii_lowercase().contains("token")
            || before.ends_with([' ', '\t']) && code(value) && !shouted(before))
    }));
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let mut found = login_values(line);
        found.extend(assigned(line));
        found.extend(elements(line));
        found.extend(options(line));
        found.extend(addresses(line));
        found.extend(words(line).filter(|word| key_like(word)).map(|word| {
            let start = word.as_ptr() as usize - line.as_ptr() as usize;
            start..start + word.len()
        }));
        secrets.extend(found.into_iter().map(|r| at + r.start..at + r.end));
        at += line.len();
    }
    secrets.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for range in secrets {
        if range.end <= done {
            continue;
        }
        if range.start >= done {
            out.push_str(&text[done..range.start]);
            out.push_str(MASK);
        }
        done = range.end;
    }
    out.push_str(&text[done..]);
    out
}

/// Whether a value without quotes is an expression or a type: `read(&x)?`,
/// `Option<String>`, `&str`.
fn code(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:&[a-z][\w<'\[]*\W*$|&?[A-Za-z_][\w.:]*[(<\[])").unwrap())
        .is_match(value)
        // A password can hold such a sign too, but rarely both of a pair. An
        // expression can be cut at a space in its arguments.
        && (!value.contains(['(', '<', '['])
            || value.contains([')', '>', ']'])
            || value.ends_with([',', '(', '[', '<']))
}

/// Whether the name that ends `before` is a setting's, all in capitals.
fn shouted(before: &str) -> bool {
    let name = before.trim_end_matches(|c: char| !c.is_alphanumeric());
    let name = name
        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default();
    !name.contains(|c: char| c.is_lowercase())
}

/// How much a name says that its value is a secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Name {
    /// A password: also a plain word is one.
    Password,
    /// A token or key by its full name.
    Secret,
    /// `key`, `auth`: only what looks like a secret itself.
    Maybe,
}

/// The parts of `DB_PASSWORD`, `accountKey`, `npm.auth-token`.
fn parts(name: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            parts.push(String::new());
            lower = false;
            continue;
        }
        if c.is_uppercase() && lower {
            parts.push(String::new());
        }
        lower = c.is_lowercase();
        parts.last_mut().unwrap().extend(c.to_lowercase());
    }
    parts
        .iter()
        .map(|part| {
            part.trim_end_matches(|c: char| c.is_ascii_digit())
                .to_owned()
        })
        .filter(|part| !part.is_empty())
        .collect()
}

fn named(name: &str) -> Option<Name> {
    const PASSWORDS: [&str; 5] = ["password", "passwd", "passphrase", "passcode", "pwd"];
    // What a key is for, where that makes it a secret one.
    const KEYS: [&str; 16] = [
        "secret",
        "access",
        "private",
        "api",
        "auth",
        "signing",
        "encryption",
        "account",
        "master",
        "shared",
        "storage",
        "service",
        "license",
        "deploy",
        "ssh",
        "admin",
    ];
    // About a secret, rather than one.
    const ABOUT: [&str; 22] = [
        "count", "rate", "name", "id", "file", "path", "dir", "url", "uri", "type", "length",
        "len", "size", "limit", "ttl", "expiry", "expires", "version", "arn", "policy", "usage",
        "enabled",
    ];
    let parts = parts(name);
    let mut best = None;
    for (at, part) in parts.iter().enumerate() {
        let before = at.checked_sub(1).map(|at| parts[at].as_str());
        let found = if PASSWORDS.iter().any(|p| part.ends_with(p)) {
            Name::Password
        } else if part == "pass" && parts.len() > 1 {
            Name::Password
        } else if [
            "secret",
            "token",
            "credential",
            "apikey",
            "accesskey",
            "secretkey",
        ]
        .iter()
        .any(|p| part.ends_with(p))
            || matches!(part.as_str(), "secrets" | "credentials" | "creds" | "cred")
        {
            Name::Secret
        } else if part == "key" && before.is_some_and(|before| KEYS.contains(&before)) {
            Name::Secret
        } else if part == "key" && before == Some("public") {
            continue;
        } else if matches!(
            part.as_str(),
            "key" | "keys" | "auth" | "sig" | "signature" | "session" | "webhook"
        ) || part == "pass" && name == "pass"
        {
            Name::Maybe
        } else {
            continue;
        };
        best = match best {
            Some(Name::Password) => best,
            Some(Name::Secret) if found == Name::Maybe => best,
            _ => Some(found),
        };
    }
    match parts.last() {
        Some(last) if best.is_some() && ABOUT.contains(&last.as_str()) => Some(Name::Maybe),
        _ => best,
    }
}

/// Stands for a value rather than being one. Unlike in a note, a value that
/// only begins like that may be a password.
fn stands_for(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let word = value.trim_end_matches([',', ';', ')', '}', ']', '.', ':']);
    value.starts_with("[redacted")
        || value.starts_with("$(")
        || !value.contains(char::is_alphanumeric)
        || ["nil", "undefined", "none", "null", "true", "false"]
            .contains(&word.to_ascii_lowercase().as_str())
        || value.chars().all(|c| matches!(c, 'x' | 'X' | '*' | '.'))
        || RE
            .get_or_init(|| {
                Regex::new(
                    r"^(?:\$[A-Za-z_]\w*|\$\{.*|\{\{.*|%[A-Za-z_]\w*%|<[^<>]*>?|(?:process\.env|os\.environ|env|secrets|ENV)[.\[].*)[,;)}\]]*$",
                )
                .unwrap()
            })
            .is_match(value)
}

/// `NAME=value`, `name: value`, `"name":"value"`, `:name => "value"`,
/// `[name] => value`, and JSON inside a string.
fn assigned(line: &str) -> Vec<Range<usize>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let names = RE.get_or_init(|| {
        Regex::new(r#"([A-Za-z_][\w.-]*)\\*["'`\])]*[ \t]*(=>|:=|=|:)[ \t]*"#).unwrap()
    });
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(name) = names.captures_at(line, from) {
        let start = name.get(0).unwrap().end();
        from = start;
        let Some(kind) = named(&name[1]) else {
            continue;
        };
        let (quoted, range) = value(line, start);
        let value = &line[range.clone()];
        // `==` compares, `::` is a path.
        if value.is_empty() || !quoted && value.starts_with(['=', ':', '&']) || stands_for(value) {
            continue;
        }
        let shell = name[1].chars().all(|c| !c.is_lowercase());
        let tight = line[..start].ends_with(['=', '>']);
        let number = value
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ','));
        let spaced = line[..start].ends_with([' ', '\t']);
        let secret = match kind {
            _ if spaced && !quoted && !shell && code(value) => false,
            _ if number && kind != Name::Password => false,
            Name::Maybe => {
                value.len() >= 8 && mixed(value) && !placeholder(value) && !value.contains("](")
            }
            _ if quoted || shell || mixed(value) => true,
            // Code: `token = self.next()`, `password: String`.
            _ if identifier(value.trim_end_matches([',', ';'])) => false,
            _ if tight => true,
            _ => {
                kind == Name::Password
                    && line[range.end..].trim().is_empty()
                    && !ORDINARY.contains(&value.to_ascii_lowercase().as_str())
            }
        };
        if secret {
            from = range.end.max(start);
            found.push(range);
        }
    }
    found
}

/// The value that starts at `start`, without its quotes, and whether it had
/// any.
fn value(line: &str, start: usize) -> (bool, Range<usize>) {
    let rest = &line[start..];
    let slashes = rest.len() - rest.trim_start_matches('\\').len();
    let quote = rest[slashes..].chars().next();
    if let Some(quote) = quote.filter(|c| matches!(c, '"' | '\'' | '`')) {
        let from = start + slashes + 1;
        // It ends at a quote escaped as the first was.
        let mut escapes = 0;
        for (at, c) in line[from..].char_indices() {
            match c {
                '\\' => escapes += 1,
                c if c == quote && escapes <= slashes => return (true, from..from + at - escapes),
                '\n' | '\r' => return (true, from..from + at),
                _ => escapes = 0,
            }
        }
        return (true, from..line.len());
    }
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`'))
        .unwrap_or(rest.len());
    let end = rest[..end]
        .trim_end_matches([',', ';', ')', '}', ']'])
        .len();
    (false, start..start + end)
}

/// `<password>value</password>`.
fn elements(line: &str) -> Vec<Range<usize>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<([\w.:-]+)(?:\s[^<>]*)?>([^<\n]+)</").unwrap())
        .captures_iter(line)
        .filter(|found| {
            let kind = named(&found[1]);
            kind.is_some_and(|kind| kind != Name::Maybe) && !stands_for(&found[2])
        })
        .map(|found| span(&found, 2))
        .collect()
}

/// `--password value`, `-u user:value`, `login -p value`, and a `.netrc`.
fn options(line: &str) -> Vec<Range<usize>> {
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static USER: OnceLock<Regex> = OnceLock::new();
    static SHORT: OnceLock<Regex> = OnceLock::new();
    static LOGIN: OnceLock<Regex> = OnceLock::new();
    static NETRC: OnceLock<Regex> = OnceLock::new();
    let values = |re: &Regex, group: usize| -> Vec<Range<usize>> {
        re.captures_iter(line)
            .map(|found| span(&found, group))
            .filter(|range| !stands_for(&line[range.clone()]))
            .collect()
    };
    let named = NAMED.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:^|\s)--?(?:[a-z0-9]+-)*(?:pass(?:word|wd|phrase)?|secret|token|(?:api|access|private|auth|secret)-?key)[ \t]+["']?([^\s"'-][^\s"']*)"#,
        )
        .unwrap()
    });
    let mut found = values(named, 1);
    let user = USER.get_or_init(|| {
        Regex::new(r#"(?:^|\s)(?:-u|--user|--proxy-user|-U)[ =]?["']?[^\s:"'/]+:([^\s"']+)"#)
            .unwrap()
    });
    // `docker run -u 1000:1000`.
    let id = |range: &Range<usize>| line[range.clone()].bytes().all(|b| b.is_ascii_digit());
    found.extend(values(user, 1).into_iter().filter(|range| !id(range)));
    let login = LOGIN.get_or_init(|| Regex::new(r"\b(?:login|sshpass|mysql\w*)\b").unwrap());
    if login.is_match(line) {
        let short =
            SHORT.get_or_init(|| Regex::new(r#"(?:^|\s)-p[ =]?["']?([^\s"'-][^\s"']*)"#).unwrap());
        found.extend(values(short, 1));
    }
    let netrc = NETRC.get_or_init(|| {
        Regex::new(r"\b(?:machine|login)\s+\S+(?:\s+login\s+\S+)?\s+password\s+(\S+)").unwrap()
    });
    found.extend(values(netrc, 1));
    found
}

/// What signs in inside a web address: all of its user part that may be a
/// secret, and the addresses of webhooks, which are secrets whole.
fn addresses(line: &str) -> Vec<Range<usize>> {
    static USER: OnceLock<Regex> = OnceLock::new();
    static HOOK: OnceLock<Regex> = OnceLock::new();
    let user =
        USER.get_or_init(|| Regex::new(r#"[A-Za-z][A-Za-z0-9+.-]*://([^\s/"'<>]+)@"#).unwrap());
    let mut found: Vec<Range<usize>> = user
        .captures_iter(line)
        .filter_map(|found| {
            let range = span(&found, 1);
            match line[range.clone()].split_once(':') {
                Some((name, value)) => (!value.is_empty() && !stands_for(value))
                    .then(|| range.start + name.len() + 1..range.end),
                None => {
                    let user = &line[range.clone()];
                    (user.len() >= 16 && mixed(user) && !stands_for(user)).then_some(range)
                }
            }
        })
        .collect();
    let hook = HOOK.get_or_init(|| {
        Regex::new(
            r#"(?i)(?:hooks\.slack\.com/[a-z]+|discord(?:app)?\.com/api/webhooks|webhook\.office\.com)/([^\s"'<>]+)"#,
        )
        .unwrap()
    });
    found.extend(hook.captures_iter(line).map(|found| span(&found, 1)));
    found
}

/// How many of its letters are in runs of three small ones or more.
fn spelled(word: &str) -> usize {
    word.split(|c: char| !c.is_ascii_lowercase())
        .map(str::len)
        .filter(|run| *run >= 3)
        .sum()
}

/// Whether a word is a key without a name. The slashes of base64 make it look
/// like a path, but a path is mostly small letters.
fn key_like(word: &str) -> bool {
    // What a linker calls a function.
    if word.starts_with("_ZN") || word.starts_with("_RN") {
        return false;
    }
    // One behind a long name or path that is spelled out.
    if word
        .split(['=', '/', '-', '_'])
        .any(|part| random(part) && spelled(part) * 2 < part.len())
    {
        return true;
    }
    // A test's name, however long and whatever numbers are in it.
    if spelled(word) * 2 >= word.len() {
        return false;
    }
    if random(word) || word.matches('/').count() <= 2 {
        return random(word);
    }
    let share =
        |test: fn(&char) -> bool| word.chars().filter(test).count() as f64 / word.len() as f64;
    word.len() >= 32
        && share(char::is_ascii_uppercase) > 0.18
        && share(char::is_ascii_lowercase) > 0.18
        && share(char::is_ascii_digit) > 0.05
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assembled here so no scanner reads the source as holding a key.
    fn token(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }

    #[test]
    fn output_is_masked_wherever_a_secret_may_be() {
        for (text, masked) in [
            (
                "db postgres://app:s3cret@db/orders up",
                "db postgres://app:[redacted]@db/orders up",
            ),
            ("PGPASSWORD=letmein99 psql", "PGPASSWORD=[redacted] psql"),
            (
                r#"{"client_secret":"abcDEF123456","id":1}"#,
                r#"{"client_secret":"[redacted]","id":1}"#,
            ),
            (
                "> Authorization: token abc def\nnext",
                "> Authorization: [redacted]\nnext",
            ),
            ("set-cookie: sid=1; path=/", "set-cookie: [redacted]"),
            (
                "deploy --api-token hunter2 --dry-run",
                "deploy --api-token [redacted] --dry-run",
            ),
            (
                "curl -u admin:pa55word! https://x.example",
                "curl -u admin:[redacted] https://x.example",
            ),
            (
                "signing with q7Rk2ZpX9vLm4TnB8sWd3YhC6 ok",
                "signing with [redacted] ok",
            ),
            (
                "Bearer abc123def456ghi789 and password: swordfish",
                "Bearer [redacted] and password: [redacted]",
            ),
        ] {
            assert_eq!(mask_output(text), masked);
        }
        let known = format!("x {} y", token("ghp_", &"a1B2c3".repeat(6)));
        assert_eq!(mask_output(&known), "x [redacted] y");
        for harmless in [
            "error[E0425]: cannot find value `token` in this scope",
            "  --> src/lib.rs:12:5\n   |\n12 |     let password = read();",
            "commit c0c7c60b1f2e3d4c5b6a79880716253443526170",
            "test auth::login_works ... FAILED",
            "npm test --token $NPM_TOKEN",
        ] {
            assert_eq!(mask_output(harmless), harmless);
        }
    }

    #[test]
    fn values_named_like_a_secret_are_masked_in_every_notation() {
        let hex = "9f86d081884c7d659a2feaa0c55ad015";
        for text in [
            "DB_PASS=~",
            "SMTP_PASS: ~",
            "MYSQL_PWD=~",
            "export SECRET_KEY=~",
            "SECRET_KEY: ~",
            r#"{"SECRET_KEY":"~","id":1}"#,
            r#"stripe_key: "~""#,
            "DefaultEndpointsProtocol=https;AccountName=x;AccountKey=~;EndpointSuffix=y",
            r#"msg="{\"DB_PASSWORD\":\"~\",\"x\":1}""#,
            r#"{"DB_PASSWORD"=>"~"}"#,
            "[password] => ~",
            r#"password := "~""#,
            "<password>~</password>",
            r#"<add key="x"/><clientSecret type="a">~</clientSecret>"#,
            "machine h login ci password ~",
            "docker login -u ci -p ~ registry.example",
            "curl -u admin:~ https://x.example",
            "PGPASSWORD=~ psql -h db",
            "mysql -uroot -p~ orders",
            "https://user:~@host/x",
            "npm_config__authToken=~",
            "  API_TOKEN: '~'",
        ] {
            for secret in [hex, "Tr0ub4dor", "$ecret99!", "@bc!def#1"] {
                let weak = text.contains("stripe_key");
                if weak && secret != hex || text.contains("://") && secret.contains('#') {
                    continue;
                }
                let masked = mask_output(&text.replace('~', secret));
                assert!(!masked.contains(secret), "{masked}");
                assert!(masked.contains(MASK), "{masked}");
            }
        }
        for (text, secret) in [
            ("DB_PASSWORD=\"correct-horse-battery\"", "horse"),
            ("password = 'correct horse'", "horse"),
            ("DB_PASSWORD=hunter", "hunter"),
            ("postgres://app:p@ss99word@db/x", "ss99"),
            ("password: Abc(def9", "def9"),
            ("db password: Tr0ub[4dor&3x", "4dor"),
            ("password = hunter<22!x", "22!x"),
            ("token: abcD12(eF34gh", "eF34"),
            (
                "organization_deployment_registration=q7Rk2ZpX9vLm4TnB8sWd3YhC6",
                "q7Rk",
            ),
            (
                "downloads/notifications/subscriptions/q7Rk2ZpX9vLm4TnB8sWd3YhC6",
                "q7Rk",
            ),
            ("curl -u admin:swordfish https://x", "swordfish"),
            ("\"auth\": \"Y2k6aHVudGVyMjI=\"", "Y2k6"),
            ("DB_PASSWORD=\"a\\\"b99\\\"c\" x", "b99"),
        ] {
            let masked = mask_output(text);
            assert!(!masked.contains(secret), "{masked}");
        }
        let clone = format!("git clone https://{hex}@host/x");
        assert_eq!(mask_output(&clone), "git clone https://[redacted]@host/x");
        let hook = token("https://hooks.slack.com/", "services/T0/B0/abcdef");
        assert_eq!(
            mask_output(&hook),
            "https://hooks.slack.com/services/[redacted]"
        );
    }

    #[test]
    fn a_key_is_masked_with_its_slashes_and_when_it_is_cut() {
        let key = "wJ/lrXU/nFEMI/K7M/DENGbP/xRfiC/YEXA5PLEK8Y/a9Q";
        assert_eq!(mask_output(&format!("got {key} ok")), "got [redacted] ok");
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQ/EFAASCBKcwggSjAgEAAoIBAQC";
        let begin = |kind: &str| token("-----BEGIN ", &format!("{kind}-----"));
        let end = |kind: &str| token("-----END ", &format!("{kind}-----"));
        for kind in ["PRIVATE KEY", "PGP PRIVATE KEY BLOCK"] {
            let whole = format!("a\n{}\n{body}\nabc=\n{}\nb", begin(kind), end(kind));
            assert_eq!(mask_keys(&whole), "a\n[redacted private key]\n\n\n\nb");
        }
        let kind = "RSA PRIVATE KEY";
        let head = format!("a\n{}\n{body}\n{body}\nthe build failed: 1", begin(kind));
        let masked = mask_keys(&head);
        assert_eq!(masked, "a\n[redacted private key]\n\n\nthe build failed: 1");
        let tail = format!("the build: 1\n{body}\nabc=\n{}\nlast", end(kind));
        let masked = mask_keys(&tail);
        assert_eq!(masked, "the build: 1\n[redacted private key]\n\n\nlast");
        // A mention does not cost the log around it.
        let mention = format!("expected '{}' at 1:1\n##[error]it failed", begin(kind));
        assert!(mask_keys(&mention).ends_with("\n##[error]it failed"));
    }

    #[test]
    fn what_a_build_says_stays_readable() {
        for text in [
            "PASS: test_login2",
            "test result: ok. 12 passed; 0 failed; 3 ignored",
            "    let token = self.next_token();",
            "error: unexpected token: `;`",
            "max_tokens=4096 token_count: 512",
            "thread 'auth::tests::key' panicked at src/auth/key.rs:10:5:",
            "  password: String,",
            "    fn login(password: &str) -> Token",
            "TOKEN=$TOKEN PASSWORD=${PASSWORD} KEY=<your key> SECRET=***",
            "password: null, secret: undefined",
            "env.API_TOKEN: process.env.API_TOKEN",
            "/Users/runner/work/App/App/Library/Developer/Xcode/DerivedData/Build",
            "docker run -u 1000:1000 -p 8080:80 app",
            "ssh://git@github.com/o/r.git",
            "author: Priya, monkey: 3, keyboard: us2layout",
            "at https://example.com/a/b?c=1#L20",
            "token == Token::Semi",
            "--- FAIL: TestHandlerReturnsHTTP404WhenUserMissing (0.00s)",
            "FAILED tests/test_api.py::test_OAuth2TokenRefreshReturns401OnExpiry",
            "ld: symbol _ZN4core3fmt9Formatter12pad_integral17h8A3fB2c1D0e9f7a6E not found",
            "    let token = self.next_token()?;",
            "12 | let password = read_password(&cfg)?;",
            "    let secret = Secret::from_bytes(&raw[..32])?;",
            "    password: Option<String>,",
        ] {
            assert_eq!(mask_output(text), text);
        }
    }
}
