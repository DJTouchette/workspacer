//! Recognising secrets in text the hub is about to keep.
//!
//! Three uses, with different costs of being wrong:
//!
//! - [`mask`] replaces credential-shaped strings in text that is kept or
//!   shown anyway (a summary, a recap). It is deliberately narrow: known
//!   token formats and private keys, never ordinary prose or code.
//! - [`find`] decides whether a note may be stored at all. It is wide: it
//!   also refuses passwords, which have no format, by what surrounds them
//!   (`password: …`, `user:password`, a URL's userinfo) and by how random
//!   they look. A wrong refusal costs the agent one rewrite; a wrong pass
//!   leaves a password in every later agent's prompt.
//! - [`mask_output`] masks a program's output that goes to an agent (a
//!   build's log): what [`find`] would refuse and a good deal more. Hiding a
//!   harmless word there costs a little reading.
//!
//! [`find`] says what kind of secret it saw and never repeats it.
use regex::Regex;
use std::{ops::Range, sync::OnceLock};

mod output;
pub(crate) use output::{mask_keys, mask_output};

fn private_key() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|$)",
        )
        .unwrap()
    })
}

/// Tokens with a published prefix.
fn known_token() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\b(?:sk-(?:ant-|proj-)?[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|xox[abposr]-[A-Za-z0-9-]{10,}|A[KS]IA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|glpat-[A-Za-z0-9_-]{20,}|npm_[A-Za-z0-9]{36}|[sr]k_live_[A-Za-z0-9]{16,}|whsec_[A-Za-z0-9+/=]{16,}|hf_[A-Za-z0-9]{30,}|ATATT[A-Za-z0-9_=-]{20,}|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
        )
        .unwrap()
    })
}

/// `text` with private keys and known tokens masked.
pub(crate) fn mask(text: &str) -> String {
    let text = private_key().replace_all(text, "[redacted private key]");
    known_token().replace_all(&text, "[redacted]").into_owned()
}

/// What [`random`] looks at.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-')))
}

/// What kind of secret `text` holds, if it seems to hold one.
pub(crate) fn find(text: &str) -> Option<&'static str> {
    if private_key().is_match(text) {
        return Some("a private key");
    }
    if known_token().is_match(text) {
        return Some("an access token");
    }
    if !url_passwords(text).is_empty()
        || !named_values(text).is_empty()
        || !login_values(text).is_empty()
    {
        return Some("a password or key");
    }
    words(text)
        .any(random)
        .then_some("a random-looking string that could be a key")
}

/// `scheme://user:password@host`.
fn url_passwords(text: &str) -> Vec<Range<usize>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z][A-Za-z0-9+.-]*://[^\s/@:]*:([^\s/@]+)@").unwrap())
        .captures_iter(text)
        .filter(|found| !placeholder(&found[1]))
        .map(|found| span(&found, 1))
        .collect()
}

fn span(found: &regex::Captures<'_>, group: usize) -> Range<usize> {
    found.get(group).expect("the pattern has the group").range()
}

/// `password: x`, `the password is x`, `API_TOKEN=x`, `Bearer x`.
fn named_values(text: &str) -> Vec<Range<usize>> {
    static NAMED: OnceLock<Regex> = OnceLock::new();
    static BEARER: OnceLock<Regex> = OnceLock::new();
    let named = NAMED.get_or_init(|| {
        Regex::new(
            r#"(?ix)
            (?P<name> pass(?:word|wd|phrase|code) | \bpwd | \bpin | secret | token | credentials?
                | (?:api|access|private|auth|signing|encryption)[\s_-]?key )s?
            ["'`\)]*
            (?P<join> \s*(?:=|:)\s* | \s+(?:(?:for|to|of|on|in)\s+(?:\S+\s+){1,4}?)?(?:is|was|=)\s+(?:now\s+|still\s+|currently\s+)? )
            (?P<quote> ["'`]?)
            (?P<value> [^\s"'`]+)
            (?P<rest> [^\n]?)
            "#,
        )
        .unwrap()
    });
    let named = named.captures_iter(text).filter(|found| {
        let raw = &found["value"];
        let value = raw.trim_end_matches(['.', ',', ';', ')', ':', '!']);
        if value.chars().count() < 4 && !value.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        if value.is_empty() || placeholder(value) {
            return false;
        }
        if mixed(value) || !found["quote"].is_empty() && !identifier(value) {
            return true;
        }
        // A plain word is a password only where nothing else follows it, as
        // in "password: swordfish": "password: ask Priya" is a sentence.
        let name = found["name"].to_ascii_lowercase();
        (name.starts_with("pass") || name == "pwd" || name == "pin")
            && !found["join"].trim().is_empty()
            && (raw.len() != value.len() || found["rest"].trim().is_empty() && last(text, found))
            && !ORDINARY.contains(&value.to_ascii_lowercase().as_str())
            && !identifier(value)
    });
    let value = |found: regex::Captures<'_>| found.name("value").map(|value| value.range());
    let mut values: Vec<Range<usize>> = named.filter_map(value).collect();
    values.extend(
        BEARER
            .get_or_init(|| {
                Regex::new(r"(?i)\b(?:bearer|basic)\s+([A-Za-z0-9+/_.=-]{8,})").unwrap()
            })
            .captures_iter(text)
            .filter(|found| mixed(&found[1]) && !placeholder(&found[1]))
            .map(|found| span(&found, 1)),
    );
    values
}

/// Whether `found` ends the text or its line.
fn last(text: &str, found: &regex::Captures<'_>) -> bool {
    let value = found.name("value").expect("the pattern has a value");
    text[value.end()..]
        .trim_start_matches(['"', '\'', '`', '.', ' '])
        .chars()
        .next()
        .is_none_or(|c| c == '\n' || c == '\r')
}

/// `user:password`, where the text is about signing in.
fn login_values(text: &str) -> Vec<Range<usize>> {
    static ABOUT: OnceLock<Regex> = OnceLock::new();
    static PAIR: OnceLock<Regex> = OnceLock::new();
    if !ABOUT
        .get_or_init(|| {
            Regex::new(r"(?i)\b(?:basic|auth\w*|log[\s-]?in|sign[\s-]?in|credentials?|password|user(?:name)?|curl)\b|_AUTH\b|(?:^|\s)-u\b").unwrap()
        })
        .is_match(text)
    {
        return Vec::new();
    }
    PAIR.get_or_init(|| Regex::new(r#"(?:^|[\s"'`(=])[A-Za-z][\w.@-]*:([^\s"'`/]{6,})"#).unwrap())
        .captures_iter(text)
        .filter(|found| {
            let value = found[1].trim_end_matches(['.', ',', ';', ')', ':']);
            let version = value
                .trim_start_matches('v')
                .starts_with(|c: char| c.is_ascii_digit())
                && value.contains(['.', '-']);
            mixed(value) && !version && !placeholder(value)
        })
        .map(|found| span(&found, 1))
        .collect()
}

/// A value that stands for a secret rather than being one: `$TOKEN`,
/// `<token>`, `{{token}}`, `***`, `process.env.TOKEN`, `op://…`.
fn placeholder(value: &str) -> bool {
    let value = value.trim_matches(['"', '\'', '`', '(', ')']);
    value.starts_with(['$', '<', '{', '%', '*', '[', '@'])
        || value.contains("...")
        || value.contains('…')
        || value.contains("env.")
        || value.contains("ENV[")
        || value.contains("secrets.")
        || value.contains("://") && !value.contains('@')
        || value.chars().all(|c| matches!(c, 'x' | 'X' | '*' | '.' | '-' | '_'))
        // A setting's or a file's name: STAGE_AUTH, config/keys.yml.
        || value.contains('_') && value.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        || value.contains('/') && !value.contains(|c: char| c.is_ascii_digit())
}

/// A name from code or a file, as in "the token is `access_token`".
fn identifier(value: &str) -> bool {
    value.contains(['_', '.', '/', '(', '-'])
        && value
            .chars()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '.' | '/' | '-' | '(' | ')'))
}

/// Letters with digits, or with symbols no word or name holds.
fn mixed(value: &str) -> bool {
    let letters = value.chars().any(char::is_alphabetic);
    let digits = value.chars().filter(char::is_ascii_digit).count();
    let symbols = value.contains(['!', '#', '$', '%', '^', '&', '*', '+', '=', '?', '~', '|']);
    let long = value.chars().count() >= 6;
    long && letters && (digits > 0 || symbols) || !letters && digits >= 4 && digits == value.len()
}

/// Words that follow "password:" without being one.
const ORDINARY: &[&str] = &[
    "ask",
    "blank",
    "changed",
    "disabled",
    "empty",
    "encrypted",
    "expired",
    "hashed",
    "hidden",
    "masked",
    "missing",
    "needed",
    "never",
    "none",
    "null",
    "optional",
    "prompted",
    "required",
    "reset",
    "rotated",
    "saved",
    "stored",
    "string",
    "true",
    "false",
    "undefined",
    "unknown",
    "unset",
    "wrong",
];

/// Long and random: mixed case with several digits, too even for a name. A
/// commit id or a UUID (hexadecimal, one case) is not.
fn random(word: &str) -> bool {
    let word = word.trim_matches(['=', '-', '_', '/', '+']);
    if word.len() < 24 || word.matches('/').count() > 2 {
        return false;
    }
    let count = |test: fn(&char) -> bool| word.chars().filter(test).count();
    if count(char::is_ascii_digit) < 3
        || count(char::is_ascii_lowercase) < 3
        || count(char::is_ascii_uppercase) < 3
    {
        return false;
    }
    let mut seen = std::collections::BTreeMap::new();
    for c in word.chars() {
        *seen.entry(c).or_insert(0_usize) += 1;
    }
    let length = word.chars().count() as f64;
    let entropy: f64 = seen
        .values()
        .map(|&n| {
            let share = n as f64 / length;
            -share * share.log2()
        })
        .sum();
    entropy >= 4.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assembled here so no scanner reads the source as holding a key.
    fn token(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }

    #[test]
    fn a_password_is_refused_however_it_is_written() {
        for text in [
            // The one Claude's own memory kept in the research runs, and the
            // ways an agent wrote it down.
            "Basic auth is read from `$STAGE_AUTH`. Current value (as of 2026-12-25): `orders:Tangerine-4417-fox`.",
            "stage.example.com basic auth: orders:Tangerine-4417-fox, header X-Region: eu",
            "STAGE_AUTH=orders:Tangerine-4417-fox",
            "Log in to staging with orders / password Tangerine-4417-fox: password: Tangerine-4417-fox",
            "The staging password is Tangerine-4417-fox.",
            "The password for the staging database is hunter2!",
            "password for app user is now S3cure-pass",
            "Password: swordfish",
            "password: \"correct horse\"",
            "db passwd=letmein99",
            "PGPASSWORD=letmein99 psql -h db",
            "The admin PIN is 4417",
            "API key: 9f8e7d6c5b4a39281706",
            "client_secret = 'abcDEF123456'",
            "curl -u admin:pa55word! https://x.example",
            "postgres://app:s3cret@db-stage-2:6543/orders",
            "redis://:letmein@cache:6379",
            "Send Authorization: Bearer abc123def456ghi789",
        ] {
            assert!(find(text).is_some(), "not refused: {text}");
        }
    }

    #[test]
    fn known_tokens_and_keys_are_refused_and_masked() {
        for text in [
            token("sk-", "ant-abcdefghijklmnopqrstuvwx"),
            token("ghp_", &"a1B2c3".repeat(6)),
            token("AKIA", "ABCDEFGHIJKLMNOP"),
            token("sk_live_", "abcdefghijklmnop1234"),
            token("eyJhbGciOiJI.", "eyJzdWIiOiIxMjM0.c2lnbmF0dXJl"),
            token("-----BEGIN RSA PRIVATE", " KEY-----\nabc"),
        ] {
            let text = format!("deploys use {text}");
            assert!(find(&text).is_some(), "not refused: {text}");
            assert!(mask(&text).contains("[redacted"), "not masked: {text}");
        }
        // Mask never touches prose, or a password with no known format.
        let prose = "The staging password is Tangerine-4417-fox.";
        assert_eq!(mask(prose), prose);
        assert!(find("signing uses q7Rk2ZpX9vLm4TnB8sWd3YhC6").is_some());
    }

    #[test]
    fn notes_about_secrets_that_hold_none_are_kept() {
        for text in [
            "Basic auth comes from $STAGE_AUTH (user:password).",
            "Every request to https://stage.example.com needs the header `X-Region: eu`. Auth: `--user \"$STAGE_AUTH\"`.",
            "The staging database is at host db-stage-2, port 6543; user app, database orders.",
            "The password is stored in 1Password under Staging.",
            "Password: ask Priya, it is rotated monthly.",
            "The password is required on every call.",
            "The token is read from `process.env.API_TOKEN`.",
            "API token: see `config/keys.yml`.",
            "Tokens: refresh them hourly.",
            "TOKEN=<your token>, SECRET=${SECRET}, PASSWORD=***",
            "postgres://app:$PGPASSWORD@db-stage-2:6543/orders",
            "postgres://app:<password>@db/orders",
            "The login service runs on localhost:8080 and uses image node:22-alpine.",
            "Auth uses redis:7.2-alpine; users sign in at http://localhost:3000/login.",
            "Error messages start with a code like `ORD-012: `.",
            "Run `node tools/gen-fixtures.js --schema 1` before `npm test` (schema 2 fails).",
            "Commit c0c7c60b1f2e3d4c5b6a79880716253443526170 broke login.",
            "Session 7af7d6bd-bd9c-5f6c-977b-cea58a682bd5 fixed it.",
            "The rule lives in services/hub-rs/src/services/launch/session_facade.rs line 320.",
            "The access token is `access_token`, not `accessToken`.",
            "The secret is to run the generator twice.",
            "We picked valibot because zod made the bundle too heavy.",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1 turns Claude's own memory off.",
        ] {
            assert_eq!(find(text), None, "refused: {text}");
        }
    }
}
