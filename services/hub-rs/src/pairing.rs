//! Pairing codes: how a phone or browser becomes a paired device without a
//! long-lived credential ever appearing in a URL.
//!
//! The owner mints a code for one scope (`remote.pairingCode`, or
//! `workspacer token pair`). The link carries it in the fragment
//! (`/m-next/#pair=<code>`), which browsers never send to a server; the page posts
//! it to `/auth/pair`, which redeems it once and answers with a device session
//! credential in an HttpOnly cookie. A code lives [`CODE_TTL`], works once,
//! and is stored only as its SHA-256 in `pairing-codes.json` beside the token
//! store, so the CLI and a running hub share it.
use crate::auth::{self, Scope};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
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
    /// The device it pairs may message sessions that run with their
    /// permission checks off (`auth::Record::drives_full_access`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    drives_full_access: bool,
}
/// What a code buys: a device of this scope, and whether that Triage device
/// may message sessions that run with their permission checks off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    pub scope: Scope,
    pub drives_full_access: bool,
}
impl From<Scope> for Grant {
    fn from(scope: Scope) -> Self {
        Self {
            scope,
            drives_full_access: false,
        }
    }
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

/// A fresh code for `grant` (view, triage or operator) and when it expires.
pub fn mint(tokens: &Path, grant: impl Into<Grant>) -> Result<(String, String)> {
    let Grant {
        scope,
        drives_full_access,
    } = grant.into();
    if !matches!(scope, Scope::View | Scope::Triage | Scope::Operator) {
        bail!("pairing scope must be view, triage or operator");
    }
    if drives_full_access {
        // Said now, not when the phone redeems it.
        auth::new_session(scope, "")?.1.allow_full_access()?;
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
        drives_full_access,
    });
    let excess = codes.len().saturating_sub(MAX_CODES);
    codes.drain(..excess);
    save(&path, &codes)?;
    Ok((code, expires))
}

/// Redeem `code` once: what it was minted for, or `None` when it is
/// unknown, used or expired (deliberately indistinguishable to the caller).
pub fn redeem(tokens: &Path, code: &str) -> Result<Option<Grant>> {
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
    let grant = found.map(|index| codes.remove(index)).and_then(|code| {
        let scope = match code.scope.as_str() {
            "view" => Scope::View,
            "triage" => Scope::Triage,
            "operator" => Scope::Operator,
            _ => return None,
        };
        Some(Grant {
            scope,
            drives_full_access: code.drives_full_access,
        })
    });
    if found.is_some() || codes.len() != before {
        save(&path, &codes)?;
    }
    Ok(grant)
}

/// Redeem `code` and store the device session it buys: the session's secret
/// (for the cookie) and record, or `None` for a code that does not redeem.
pub fn pair(tokens: &Path, code: &str) -> Result<Option<(String, auth::Record)>> {
    let Some(grant) = redeem(tokens, code)? else {
        return Ok(None);
    };
    auth::mint_paired(tokens, grant).map(Some)
}

/// Redeem `code` for a device that proves itself with `key`
/// (`server::device`): its record, or `None` for a code that does not redeem.
pub(crate) fn pair_keyed(
    tokens: &Path,
    code: &str,
    key: &auth::DeviceKey,
) -> Result<Option<auth::Record>> {
    let Some(grant) = redeem(tokens, code)? else {
        return Ok(None);
    };
    auth::mint_keyed(tokens, grant, key).map(Some)
}

/// Failed pairing attempts one peer may make in [`WINDOW`] before
/// `/auth/pair` answers it 429. Codes are 144 random bits, so this is not
/// what stops a guess; it keeps a misbehaving client from turning the route
/// into a CPU and disk-write loop, and makes a guessing run loud.
const MAX_FAILURES: usize = 10;
/// Failed attempts from all peers together in [`WINDOW`] before everyone
/// waits: the ceiling when many addresses guess at once.
const MAX_GLOBAL_FAILURES: usize = 200;
/// Peers remembered at once; past it the one idle longest is forgotten.
const MAX_PEERS: usize = 1024;
const WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Failures {
    global: VecDeque<Instant>,
    peers: HashMap<String, VecDeque<Instant>>,
}

/// One limiter per hub listener, with a bucket per peer (see
/// `session::peer_key`: the socket address, or for a proxy on this machine
/// such as Tailscale Serve the client address it forwards) so one peer's
/// failures do not lock out another, under a larger global ceiling.
#[derive(Default)]
pub struct Limiter {
    failures: Mutex<Failures>,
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
    fn wait(failures: &VecDeque<Instant>, limit: usize, now: Instant) -> Option<u64> {
        (failures.len() >= limit).then(|| {
            let oldest = *failures.front().expect("non-empty");
            WINDOW
                .saturating_sub(now.duration_since(oldest))
                .as_secs()
                .max(1)
        })
    }
    /// `Err(seconds)` to wait while `peer` (or everyone) is locked out.
    pub fn check(&self, peer: &str) -> std::result::Result<(), u64> {
        let now = Instant::now();
        let mut state = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut state.global, now);
        if let Some(wait) = Self::wait(&state.global, MAX_GLOBAL_FAILURES, now) {
            return Err(wait);
        }
        if let Some(failures) = state.peers.get_mut(peer) {
            Self::prune(failures, now);
            if let Some(wait) = Self::wait(failures, MAX_FAILURES, now) {
                return Err(wait);
            }
        }
        Ok(())
    }
    pub fn fail(&self, peer: &str) {
        let now = Instant::now();
        let mut state = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune(&mut state.global, now);
        state.global.push_back(now);
        if !state.peers.contains_key(peer) && state.peers.len() >= MAX_PEERS {
            state.peers.retain(|_, failures| {
                Self::prune(failures, now);
                !failures.is_empty()
            });
            if state.peers.len() >= MAX_PEERS
                && let Some(idle) = state
                    .peers
                    .iter()
                    .min_by_key(|(_, failures)| failures.back().copied())
                    .map(|(peer, _)| peer.clone())
            {
                state.peers.remove(&idle);
            }
        }
        let failures = state.peers.entry(peer.to_owned()).or_default();
        Self::prune(failures, now);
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
        assert_eq!(redeem(&tokens, &code).unwrap(), Some(Scope::Triage.into()));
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
    fn only_a_triage_code_that_says_so_pairs_a_device_that_drives_full_access() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.json");
        let grant = |scope, drives_full_access| Grant {
            scope,
            drives_full_access,
        };
        let device = |grant: Grant| {
            let (code, _) = mint(&tokens, grant).unwrap();
            pair(&tokens, &code).unwrap().unwrap().1
        };
        assert!(device(grant(Scope::Triage, true)).drives_full_access());
        for scope in [Scope::View, Scope::Triage, Scope::Operator] {
            assert!(!device(grant(scope, false)).drives_full_access());
        }
        for scope in [Scope::View, Scope::Operator] {
            let error = mint(&tokens, grant(scope, true)).unwrap_err().to_string();
            assert!(error.contains("only Triage"), "{error}");
        }
        // A code from before it, and one written by a release that has it.
        let codes = r#"[{"hash":"h","scope":"triage","expires":"2026-01-01T00:00:00Z"}]"#;
        let codes: Vec<Code> = serde_json::from_str(codes).unwrap();
        assert!(!codes[0].drives_full_access);
        assert!(!serde_json::to_string(&codes).unwrap().contains("drives"));
    }

    #[test]
    fn limiter_locks_out_one_peer_under_a_global_ceiling() {
        let limiter = Limiter::default();
        for _ in 0..MAX_FAILURES {
            assert!(limiter.check("203.0.113.5").is_ok());
            limiter.fail("203.0.113.5");
        }
        let wait = limiter.check("203.0.113.5").unwrap_err();
        assert!((1..=60).contains(&wait));
        // Another peer is not locked out by the first one's failures.
        assert!(limiter.check("203.0.113.6").is_ok());
        // Many peers together hit the global ceiling, which binds everyone.
        for n in 0..MAX_GLOBAL_FAILURES {
            limiter.fail(&format!("peer-{n}"));
        }
        assert!(limiter.check("203.0.113.7").is_err());
    }
    #[test]
    fn the_peer_table_is_bounded() {
        let limiter = Limiter::default();
        for n in 0..MAX_PEERS + 50 {
            limiter.fail(&format!("peer-{n}"));
        }
        let state = limiter.failures.lock().unwrap();
        assert!(state.peers.len() <= MAX_PEERS);
        // The newest peer is remembered; one of the first is gone.
        assert!(
            state
                .peers
                .contains_key(&format!("peer-{}", MAX_PEERS + 49))
        );
        assert!(!state.peers.contains_key("peer-0"));
    }
}
