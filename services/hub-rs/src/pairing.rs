//! Pairing codes: how a phone or browser becomes a paired device without a
//! long-lived credential ever appearing in a URL.
//!
//! The owner mints a code for one scope (`remote.pairingCode`, or
//! `workspacer token pair`). The link carries it in the fragment
//! (`/m#pair=<code>`), which browsers never send to a server; the page posts
//! it to `/auth/pair`, which redeems it once and answers with a device session
//! credential in an HttpOnly cookie. A code lives [`CODE_TTL`], works once,
//! and is stored only as its SHA-256 in `pairing-codes.json` beside the token
//! store, so the CLI and a running hub share it.
use crate::auth::{self, Scope};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

/// How long a pairing code can be redeemed.
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// Unredeemed codes kept per store; minting past it drops the oldest.
const MAX_CODES: usize = 32;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Code {
    hash: String,
    scope: String,
    expires: String,
}

/// The code store beside `tokens`.
pub fn codes_path(tokens: &Path) -> PathBuf {
    tokens.with_file_name("pairing-codes.json")
}

fn load(path: &Path) -> Vec<Code> {
    // A missing or unreadable store holds no redeemable code: fail closed.
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(path: &Path, codes: &[Code]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::Builder::new()
        .prefix(".pairing-codes-")
        .suffix(".json")
        .tempfile_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let mut bytes = serde_json::to_vec_pretty(codes)?;
    bytes.push(b'\n');
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn live(codes: Vec<Code>, now: chrono::DateTime<chrono::Utc>) -> Vec<Code> {
    codes
        .into_iter()
        .filter(|code| chrono::DateTime::parse_from_rfc3339(&code.expires).is_ok_and(|at| at > now))
        .collect()
}

/// A fresh code for `scope` (view, triage or operator) and when it expires.
pub fn mint(tokens: &Path, scope: Scope) -> Result<(String, String)> {
    if !matches!(scope, Scope::View | Scope::Triage | Scope::Operator) {
        bail!("pairing scope must be view, triage or operator");
    }
    let path = codes_path(tokens);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let _guard = auth::StoreLock::take(&path)?;
    let code = auth::random_secret(18)?;
    let now = chrono::Utc::now();
    let expires = auth::rfc3339(now + chrono::Duration::from_std(CODE_TTL)?);
    let mut codes = live(load(&path), now);
    codes.push(Code {
        hash: auth::fingerprint(&code),
        scope: scope.name().into(),
        expires: expires.clone(),
    });
    let excess = codes.len().saturating_sub(MAX_CODES);
    codes.drain(..excess);
    save(&path, &codes)?;
    Ok((code, expires))
}

/// Redeem `code` once: the scope it was minted for, or `None` when it is
/// unknown, used or expired (deliberately indistinguishable to the caller).
pub fn redeem(tokens: &Path, code: &str) -> Result<Option<Scope>> {
    let code = code.trim();
    if code.is_empty() || code.len() > 128 {
        return Ok(None);
    }
    let path = codes_path(tokens);
    if !path.exists() {
        return Ok(None);
    }
    let _guard = auth::StoreLock::take(&path)?;
    let digest = auth::fingerprint(code);
    let now = chrono::Utc::now();
    let stored = load(&path);
    let before = stored.len();
    let mut codes = live(stored, now);
    let found = codes
        .iter()
        .position(|c| auth::credential_eq(&c.hash, &digest));
    let scope = found
        .map(|index| codes.remove(index))
        .and_then(|code| match code.scope.as_str() {
            "view" => Some(Scope::View),
            "triage" => Some(Scope::Triage),
            "operator" => Some(Scope::Operator),
            _ => None,
        });
    if found.is_some() || codes.len() != before {
        save(&path, &codes)?;
    }
    Ok(scope)
}

/// Redeem `code` and store the device session it buys: the session's secret
/// (for the cookie) and record, or `None` for a code that does not redeem.
pub fn pair(tokens: &Path, code: &str) -> Result<Option<(String, auth::Record)>> {
    let Some(scope) = redeem(tokens, code)? else {
        return Ok(None);
    };
    auth::mint_session(tokens, scope, "").map(Some)
}

/// Failed pairing attempts allowed in [`WINDOW`] before `/auth/pair` answers
/// 429 for everyone. Codes are 144 random bits, so this is not what stops a
/// guess; it keeps a misbehaving client from turning the route into a CPU
/// and disk-write loop, and makes a guessing run loud.
const MAX_FAILURES: usize = 10;
const WINDOW: Duration = Duration::from_secs(60);

/// One limiter per hub listener: behind Tailscale Serve every caller is
/// loopback, so per-address buckets would be one bucket anyway.
#[derive(Default)]
pub struct Limiter {
    failures: Mutex<VecDeque<Instant>>,
}
impl Limiter {
    fn prune(failures: &mut VecDeque<Instant>, now: Instant) {
        while failures
            .front()
            .is_some_and(|at| now.duration_since(*at) >= WINDOW)
        {
            failures.pop_front();
        }
    }
    /// `Err(seconds)` to wait while locked out.
    pub fn check(&self) -> std::result::Result<(), u64> {
        let now = Instant::now();
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut failures, now);
        if failures.len() >= MAX_FAILURES {
            let oldest = *failures.front().expect("non-empty");
            let wait = WINDOW.saturating_sub(now.duration_since(oldest));
            return Err(wait.as_secs().max(1));
        }
        Ok(())
    }
    pub fn fail(&self) {
        let now = Instant::now();
        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut failures, now);
        failures.push_back(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_single_use_scoped_hashed_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.json");
        let (code, expires) = mint(&tokens, Scope::Triage).unwrap();
        assert!(code.len() >= 24);
        let stored = std::fs::read_to_string(codes_path(&tokens)).unwrap();
        assert!(!stored.contains(&code), "codes are stored hashed");
        assert!(stored.contains(&auth::fingerprint(&code)));
        let at = chrono::DateTime::parse_from_rfc3339(&expires).unwrap();
        let left = at.with_timezone(&chrono::Utc) - chrono::Utc::now();
        assert!(left <= chrono::Duration::minutes(10) && left > chrono::Duration::minutes(9));
        assert!(redeem(&tokens, "wrong-code").unwrap().is_none());
        assert_eq!(redeem(&tokens, &code).unwrap(), Some(Scope::Triage));
        assert!(redeem(&tokens, &code).unwrap().is_none(), "single use");

        // An expired code never redeems, and is pruned.
        let (old, _) = mint(&tokens, Scope::View).unwrap();
        let mut codes = load(&codes_path(&tokens));
        for c in &mut codes {
            c.expires = auth::rfc3339(chrono::Utc::now() - chrono::Duration::seconds(1));
        }
        save(&codes_path(&tokens), &codes).unwrap();
        assert!(redeem(&tokens, &old).unwrap().is_none());
        assert!(load(&codes_path(&tokens)).is_empty());

        assert!(mint(&tokens, Scope::Provider).is_err());
        assert!(
            redeem(&dir.path().join("missing/tokens.json"), &code)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn pairing_mints_a_hashed_expiring_session_of_the_code_scope() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.json");
        let (code, _) = mint(&tokens, Scope::View).unwrap();
        let (secret, record) = pair(&tokens, &code).unwrap().unwrap();
        assert!(pair(&tokens, &code).unwrap().is_none());
        assert_eq!(record.scope(), Some(Scope::View));
        assert!(record.token.is_empty() && record.is_session());
        let raw = std::fs::read_to_string(&tokens).unwrap();
        assert!(!raw.contains(&secret), "session secrets are stored hashed");
        let found = auth::Store {
            path: tokens.clone(),
        }
        .lookup(&secret)
        .unwrap();
        assert_eq!(found.id(), record.id());
        assert!(
            crate::services::topology::remote_admin::is_pairing(&found),
            "the owner's list and revoke cover device sessions"
        );
    }

    #[test]
    fn limiter_locks_out_after_repeated_failures_only() {
        let limiter = Limiter::default();
        for _ in 0..MAX_FAILURES {
            assert!(limiter.check().is_ok());
            limiter.fail();
        }
        let wait = limiter.check().unwrap_err();
        assert!((1..=60).contains(&wait));
    }
}
