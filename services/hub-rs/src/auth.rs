//! Persisted credential compatibility and provenance-aware authorization.
use crate::protocol::matches;
use anyhow::{Result, anyhow, bail};
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::OnceLock,
};

mod device_key;
pub(crate) use device_key::{DeviceKey, find_keyed, mint_keyed, refresh_keyed};

/// What a connection proved who it is with: how its record is found again
/// for as long as it is open. Only the server says a device showed its key;
/// no string on the wire can spell one.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Credential {
    Bearer(String),
    /// The [`Record::id`] of a paired device whose key signed.
    DeviceKey(String),
}
impl From<String> for Credential {
    fn from(token: String) -> Self {
        Self::Bearer(token)
    }
}
impl Credential {
    /// The `tokenId` the bus reports for it.
    pub(crate) fn id(&self) -> String {
        match self {
            Self::Bearer(token) => fingerprint(token),
            Self::DeviceKey(id) => id.clone(),
        }
    }
    /// Its live record, from records already loaded.
    pub(crate) fn find<'a>(&self, records: &'a [Record]) -> Option<&'a Record> {
        match self {
            Self::Bearer(token) => find(records, token),
            Self::DeviceKey(id) => find_keyed(records, id),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    View,
    Triage,
    Operator,
    Provider,
}
impl Scope {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw
            .trim_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
            .to_ascii_lowercase()
            .as_str()
        {
            "view" => Ok(Self::View),
            "triage" => Ok(Self::Triage),
            "operator" => Ok(Self::Operator),
            "provider" => Ok(Self::Provider),
            _ => bail!("unknown scope (want view, triage, operator, or provider)"),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Triage => "triage",
            Self::Operator => "operator",
            Self::Provider => "provider",
        }
    }
    pub fn methods(self) -> &'static [String] {
        &vocabulary().scopes[self.name()]
    }
}

/// Keep unknown/legacy metadata when rewriting a store shared with old clients.
/// No Debug implementation: records contain bearer credentials.
#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Record {
    pub token: String,
    pub scope: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    pub created: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provides: Option<Vec<String>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub facade_authority: bool,
    /// A paired device's session credential is stored only as this SHA-256
    /// (hex) of its secret, with `token` left empty. Readers that predate it
    /// see an empty bearer, which matches nothing.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token_hash: String,
    /// RFC 3339 instant after which the record no longer authenticates
    /// (sliding for paired-device sessions). Empty: never expires.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub expires: String,
    /// The [`Record::id`] of the pairing a device session was exchanged
    /// from: revoking that pairing revokes this session too.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub parent: String,
    #[serde(flatten)]
    pub metadata: BTreeMap<String, Value>,
}
/// How long a paired device's session credential lives without use. Use (at
/// most once a day) moves the expiry this far ahead again.
pub const SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);
/// Expiry is rewritten only once this much of it has been used up, so a busy
/// phone does not rewrite the credential store on every connection.
const SESSION_SLIDE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
impl Record {
    /// A stable, non-secret identifier: the stored hash of a hashed record,
    /// else the SHA-256 of its bearer (the same `tokenId` the bus reports).
    pub fn id(&self) -> String {
        if self.token_hash.is_empty() {
            fingerprint(&self.token)
        } else {
            self.token_hash.clone()
        }
    }
    /// Whether `token` (whose [`fingerprint`] is `digest`) is this record's
    /// credential. Both comparisons are constant time.
    fn presents(&self, token: &str, digest: &str) -> bool {
        if self.token_hash.is_empty() {
            !self.token.is_empty() && credential_eq(&self.token, token)
        } else {
            credential_eq(&self.token_hash, digest)
        }
    }
    /// Past its expiry. An unreadable expiry counts as expired: fail closed.
    pub fn expired(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        !self.expires.is_empty()
            && !matches!(chrono::DateTime::parse_from_rfc3339(&self.expires), Ok(at) if at > now)
    }
    /// A paired-device session: hashed at rest and expiring.
    pub fn is_session(&self) -> bool {
        !self.token_hash.is_empty()
    }
    pub fn scope(&self) -> Option<Scope> {
        // Stored scopes are exact, unlike the user-facing parse helper.
        match self.scope.as_str() {
            "view" => Some(Scope::View),
            "triage" => Some(Scope::Triage),
            "operator" => Some(Scope::Operator),
            "provider" => Some(Scope::Provider),
            _ => None,
        }
    }
    pub fn provides(&self) -> &[String] {
        if self.scope() == Some(Scope::Provider) {
            self.provides.as_deref().unwrap_or(&[])
        } else {
            &[]
        }
    }
}

/// The token-store key of a paired device's right to decide the ticket changes
/// agents propose. Only the server's owner writes it
/// (`remote.setTicketApprovals`); no credential is ever minted with it, and
/// none inherits it from the device that asked for it.
const APPROVES_TICKETS: &str = "approvesTickets";
/// The token-store key of a paired device's right to answer whether an agent's
/// browser may open a site. Given and kept like [`APPROVES_TICKETS`]
/// (`remote.setSiteApprovals`).
const DECIDES_SITES: &str = "decidesSites";
/// The token-store key of a Triage credential's right to message sessions that
/// run with their permission checks off (`sessions::full_access`). The owner
/// gives it when pairing; without it, as on every device paired before it
/// existed, those messages are refused.
const DRIVES_FULL_ACCESS: &str = "drivesFullAccess";
/// The token-store key of a linked hub's right to show and use the browsers of
/// this machine's agents. The owner gives it here, where the browsers are
/// (`workspacer token browsers`), and no credential has it otherwise.
const SHOWS_BROWSERS: &str = "showsBrowsers";
/// The methods that right opens. Not the answer for a site, which is given
/// where the agent runs, and nothing of recordings or of the owner's browser.
pub const LINKED_BROWSER: [&str; 4] = [
    workspacer_kernel::methods::BROWSER_WATCH,
    workspacer_kernel::methods::BROWSER_UNWATCH,
    workspacer_kernel::methods::BROWSER_NAVIGATE,
    workspacer_kernel::methods::BROWSER_INPUT,
];
/// Whose browser an event of `topic` shows, as far as the topic says.
fn browser_shown(topic: &str) -> Option<&str> {
    topic.strip_prefix(workspacer_kernel::events::BROWSER_FRAME_PREFIX)
}
/// Whether `session`'s browser may be shown to a linked hub at all: an agent's
/// here, never the owner's own nor one that is itself on a linked machine.
pub(crate) fn linkable_browser(session: &str) -> bool {
    !session.is_empty() && session != crate::services::browser::YOU && !session.starts_with("hub:")
}
/// The token-store key of what kind of device a session was paired from.
const DEVICE: &str = "device";
/// What [`device_kind`] can answer, and so all a name is ever built from.
const DEVICES: [&str; 8] = [
    "iPhone",
    "iPad",
    "Android device",
    "Chromebook",
    "Mac",
    "Windows PC",
    "Linux computer",
    "Browser",
];

/// The owner-only methods a device with that right may call as well: reading
/// what is proposed and deciding it. Not editing a proposal, not writing to a
/// ticket directly, and not granting the right.
pub const TICKET_DECISIONS: [&str; 4] = [
    workspacer_kernel::methods::TICKETS_PROPOSALS,
    workspacer_kernel::methods::TICKETS_APPROVE_PROPOSAL,
    workspacer_kernel::methods::TICKETS_REJECT_PROPOSAL,
    workspacer_kernel::methods::TICKETS_RESOLVE_PROPOSAL,
];

/// Whether a paired device that `decider` names (`None`: the caller holds no
/// such right) may call `method` although it is the owner's. Both the bus and
/// the handler ask this, and only its two kind below widen an owner-only method too.
pub fn may_decide_tickets(method: &str, decider: Option<&str>) -> bool {
    decider.is_some() && TICKET_DECISIONS.contains(&method)
}

/// The same for a device the owner lets answer for agents' browsers: the one
/// answer, and nothing else of `browser.*`.
pub fn may_decide_sites(method: &str, decider: Option<&str>) -> bool {
    decider.is_some() && method == workspacer_kernel::methods::BROWSER_DECIDE_SITE
}

/// The owner-only methods a paired device with Full control may call as well:
/// reviewing a pull request and finishing it. No right of their own has to be
/// given: such a device can already push and act for the user in every other
/// way. Each is still the user's own click ([`PERSONAL_METHODS`]).
pub const PULL_REQUEST_WRITES: [&str; 3] = [
    workspacer_kernel::methods::PR_SUBMIT_REVIEW,
    workspacer_kernel::methods::PR_MERGE,
    workspacer_kernel::methods::PR_MARK_READY,
];

/// The same for a pull request, by a device with Full control.
pub fn may_finish_pull_requests(method: &str, decider: Option<&str>) -> bool {
    decider.is_some() && PULL_REQUEST_WRITES.contains(&method)
}

/// A right to decide that the owner can give one paired device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionRight {
    /// The ticket changes agents propose.
    Tickets,
    /// The sites agents' browsers ask to open.
    Sites,
}

/// The right that `method` needs of a paired device, or whose state it tells.
pub(crate) fn decision_right(method: &str) -> Option<DecisionRight> {
    use workspacer_kernel::methods as m;
    match method {
        m::BROWSER_DECIDE_SITE | m::REMOTE_PAIRING_INFO => Some(DecisionRight::Sites),
        m::TICKETS_PROPOSAL_STATUS => Some(DecisionRight::Tickets),
        _ => TICKET_DECISIONS
            .contains(&method)
            .then_some(DecisionRight::Tickets),
    }
}

/// Whether `method` asks which paired device calls it.
pub(crate) fn needs_decider(method: &str) -> bool {
    decision_right(method).is_some() || PULL_REQUEST_WRITES.contains(&method)
}

/// The kind of device a browser's `User-Agent` names, for the owner to tell
/// their devices apart by. One of a fixed set: the header is the device's own
/// claim and is not stored.
pub fn device_kind(user_agent: &str) -> &'static str {
    let has = |word: &str| user_agent.contains(word);
    if has("iPhone") {
        DEVICES[0]
    } else if has("iPad") {
        DEVICES[1]
    } else if has("Android") {
        DEVICES[2]
    } else if has("CrOS") {
        DEVICES[3]
    } else if has("Macintosh") {
        DEVICES[4]
    } else if has("Windows") {
        DEVICES[5]
    } else if has("Linux") {
        DEVICES[6]
    } else {
        DEVICES[7]
    }
}

impl DecisionRight {
    fn key(self) -> &'static str {
        match self {
            Self::Tickets => APPROVES_TICKETS,
            Self::Sites => DECIDES_SITES,
        }
    }
}

impl Record {
    /// Whether this record may decide what `method` decides, for the methods
    /// that ask ([`needs_decider`]).
    pub(crate) fn decides_by(&self, method: &str) -> bool {
        match decision_right(method) {
            Some(right) => self.decides(right),
            None => PULL_REQUEST_WRITES.contains(&method) && self.is_full_control_device(),
        }
    }

    /// One person's paired device with Full control. Never a shared link, a
    /// session's token (`session:`), a provider, a peer's or a facade's
    /// credential, or a view or triage device.
    pub fn is_full_control_device(&self) -> bool {
        self.is_session()
            && self.token.is_empty()
            && self.scope() == Some(Scope::Operator)
            && self.label == session_label(Scope::Operator)
            && !self.metadata.contains_key(PEER_LINK)
            && crate::services::topology::remote_admin::is_pairing(self)
    }

    /// Whether the owner may give this record a right to decide.
    pub fn may_be_decider(&self) -> bool {
        self.is_full_control_device()
    }

    /// Whether this record holds `right`: the one test both the bus and the
    /// handlers go by. What is stored counts only on a record that may hold
    /// it, however it got there.
    pub fn decides(&self, right: DecisionRight) -> bool {
        self.may_be_decider() && self.metadata.get(right.key()) == Some(&Value::Bool(true))
    }

    /// Whether the owner let this Triage credential message sessions that run
    /// with their permission checks off. Says nothing of the other scopes:
    /// Full control always may, View never sends anything.
    pub fn drives_full_access(&self) -> bool {
        self.scope() == Some(Scope::Triage)
            && self.metadata.get(DRIVES_FULL_ACCESS) == Some(&Value::Bool(true))
    }

    /// This record with that right, or refused: only Triage can hold it.
    pub fn allow_full_access(&mut self) -> Result<()> {
        if self.scope() != Some(Scope::Triage) {
            bail!(
                "only Triage access can be allowed to message agents that don't ask for permission: Full control already may, and Read-only sends nothing"
            );
        }
        self.metadata.insert(DRIVES_FULL_ACCESS.into(), true.into());
        Ok(())
    }

    /// Whether a linked hub that holds this credential may show and use the
    /// browsers of this machine's agents.
    pub fn shows_browsers(&self) -> bool {
        self.metadata.get(SHOWS_BROWSERS) == Some(&Value::Bool(true))
            && self.scope() == Some(Scope::Operator)
            && self.unbindable(chrono::Utc::now()).is_none()
    }

    /// Give this record that right, or take it away. Refused for one that
    /// could not use it.
    pub fn set_shows_browsers(&mut self, allowed: bool) -> Result<()> {
        if !allowed {
            self.metadata.remove(SHOWS_BROWSERS);
            return Ok(());
        }
        if let Some(reason) = self.unbindable(chrono::Utc::now()) {
            bail!("{reason}");
        }
        if self.scope() != Some(Scope::Operator) {
            bail!("only a linked hub with Full control (--scope operator) can be shown browsers");
        }
        self.metadata.insert(SHOWS_BROWSERS.into(), true.into());
        Ok(())
    }

    /// "iPhone (paired 3 Dec 2026)": how the owner knows a paired device.
    pub fn device_name(&self) -> String {
        let kind = self
            .metadata
            .get(DEVICE)
            .and_then(Value::as_str)
            .and_then(|kind| DEVICES.into_iter().find(|known| *known == kind))
            .unwrap_or("Device");
        match chrono::DateTime::parse_from_rfc3339(&self.created) {
            Ok(at) => format!(
                "{kind} (paired {})",
                at.with_timezone(&chrono::Utc).format("%-d %b %Y")
            ),
            Err(_) => kind.to_owned(),
        }
    }
}

/// Give the paired device `id` a right to decide, or take it away. The caller
/// must already be known to be the server's owner.
pub fn set_decider(path: &Path, id: &str, right: DecisionRight, enabled: bool) -> Result<Record> {
    let now = chrono::Utc::now();
    update_records(path, |records| {
        let record = records
            .iter_mut()
            .find(|r| !id.is_empty() && r.is_session() && credential_eq(&r.token_hash, id))
            .filter(|r| !r.expired(now))
            .ok_or_else(|| anyhow!("no such paired device"))?;
        if !enabled {
            record.metadata.remove(right.key());
        } else if record.may_be_decider() {
            record.metadata.insert(right.key().into(), true.into());
        } else {
            let what = match right {
                DecisionRight::Tickets => "approve ticket changes",
                DecisionRight::Sites => "allow sites for agents",
            };
            bail!("only a device paired with Full control can {what}");
        }
        Ok(record.clone())
    })
}

/// Remember what kind of device `id` is, once.
pub fn note_device(path: &Path, record: &Record, user_agent: &str) -> Result<()> {
    if !record.is_session() || record.metadata.contains_key(DEVICE) {
        return Ok(());
    }
    update_records(path, |records| {
        if let Some(found) = records
            .iter_mut()
            .find(|r| r.is_session() && r.token_hash == record.token_hash)
        {
            found
                .metadata
                .entry(DEVICE.into())
                .or_insert_with(|| device_kind(user_agent).into());
        }
        Ok(())
    })
}

pub fn load(path: &Path) -> Result<Vec<Record>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice::<Option<Vec<Record>>>(&bytes)?.unwrap_or_default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}

/// Atomically replace the store. For read-modify-write operations use
/// `update_records` so simultaneous credential writers cannot lose records.
pub fn save(path: &Path, records: &[Record]) -> Result<()> {
    prepare_store_parent(path)?;
    let _guard = StoreLock::take(path)?;
    save_unlocked(path, records)
}
fn prepare_store_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}
/// Serializes cooperating Rust processes through a sidecar lock. Legacy
/// writers that ignore this lock must not share ownership.
pub fn update_records<T>(
    path: &Path,
    update: impl FnOnce(&mut Vec<Record>) -> Result<T>,
) -> Result<T> {
    prepare_store_parent(path)?;
    let _guard = StoreLock::take(path)?;
    let mut records = load(path)?;
    let previous = records.clone();
    let result = update(&mut records)?;
    if records != previous {
        save_unlocked(path, &records)?;
    }
    Ok(result)
}
/// How long a writer queues behind the others before it reports the store
/// as locked. Every holder does a durable replace (write, fsync, rename),
/// which costs up to a few hundred milliseconds on Windows, and a burst of
/// launches each mints its own credential: two seconds let the last of a
/// dozen queued writers fail on a healthy machine. A wedged writer is still
/// reported, and a dead one releases the lock with its process.
const STORE_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
// Keep a stable lock-file inode: unlinking it after unlock would let a waiter
// hold the old inode while a newcomer acquires a different, unprotected file.
pub(crate) struct StoreLock {
    _file: fs::File,
}
impl StoreLock {
    pub(crate) fn take(path: &Path) -> Result<Self> {
        let lock = path.with_file_name(format!(
            "{}.lock",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let file = options.open(&lock)?;
        let deadline = std::time::Instant::now() + STORE_LOCK_WAIT;
        loop {
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => return Ok(Self { _file: file }),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error() =>
                {
                    if std::time::Instant::now() >= deadline {
                        bail!("credential store is locked by another writer");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}
fn save_unlocked(path: &Path, records: &[Record]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tokens-")
        .suffix(".json")
        .tempfile_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    // One write, not one per serialized token (see `services::platform::atomic_json`).
    let mut bytes = serde_json::to_vec_pretty(records)?;
    bytes.push(b'\n');
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub(crate) fn new_record(scope: Scope, label: &str) -> Result<Record> {
    let mut bytes = [0u8; 24];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow!("credential random source unavailable"))?;
    let record = Record {
        token: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        scope: scope.name().into(),
        label: label.into(),
        created: crate::protocol::now(),
        provides: (scope == Scope::Provider).then(|| vec!["*".into()]),
        ..Record::default()
    };
    Ok(record)
}

pub(crate) fn random_secret(bytes: usize) -> Result<String> {
    let mut buffer = vec![0u8; bytes];
    rand::rngs::OsRng
        .try_fill_bytes(&mut buffer)
        .map_err(|_| anyhow!("credential random source unavailable"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer))
}
pub(crate) fn rfc3339(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
fn session_expiry(now: chrono::DateTime<chrono::Utc>) -> String {
    rfc3339(now + chrono::Duration::from_std(SESSION_TTL).expect("bounded TTL"))
}
/// The label every paired-device session carries. It starts with the pairing
/// prefix, so the owner's list and revoke cover it, but never equals the
/// per-scope legacy pairing label `remote.tokenGetOrCreate` reuses.
pub fn session_label(scope: Scope) -> String {
    format!("Remote Control: {} device", scope.name())
}
/// A paired device's session credential: the secret goes to the device once
/// (in its cookie); the store keeps only its hash, the scope and an expiry.
pub(crate) fn new_session(scope: Scope, parent: &str) -> Result<(String, Record)> {
    anyhow::ensure!(
        matches!(scope, Scope::View | Scope::Triage | Scope::Operator),
        "a device session is view, triage or operator"
    );
    let secret = random_secret(32)?;
    let record = Record {
        token_hash: fingerprint(&secret),
        scope: scope.name().into(),
        label: session_label(scope),
        created: crate::protocol::now(),
        expires: session_expiry(chrono::Utc::now()),
        parent: parent.into(),
        ..Record::default()
    };
    Ok((secret, record))
}
/// Store a new device session (see [`new_session`]) and return its secret.
pub fn mint_session(path: &Path, scope: Scope, parent: &str) -> Result<(String, Record)> {
    store_session(path, new_session(scope, parent)?)
}
/// The device session a redeemed pairing code buys.
pub(crate) fn mint_paired(path: &Path, grant: crate::pairing::Grant) -> Result<(String, Record)> {
    let (secret, mut record) = new_session(grant.scope, "")?;
    if grant.drives_full_access {
        record.allow_full_access()?;
    }
    store_session(path, (secret, record))
}
fn store_session(path: &Path, (secret, record): (String, Record)) -> Result<(String, Record)> {
    update_records(path, |records| {
        prune_dead_sessions(records, chrono::Utc::now());
        records.push(record.clone());
        Ok(())
    })?;
    Ok((secret, record))
}
/// Drop device sessions that can never authenticate again: expired, or
/// exchanged from a link that is gone or expired. Other records are never
/// touched here, so the store cannot grow by one record per device forever.
pub(crate) fn prune_dead_sessions(records: &mut Vec<Record>, now: chrono::DateTime<chrono::Utc>) {
    let live_parents: std::collections::HashSet<String> = records
        .iter()
        .filter(|p| p.parent.is_empty() && !p.expired(now))
        .map(Record::id)
        .collect();
    records.retain(|r| {
        !r.is_session()
            || (!r.expired(now) && (r.parent.is_empty() || live_parents.contains(&r.parent)))
    });
}
/// Whether `credential` may message sessions that run with their
/// permission checks off: its own record says so, or, for a device session
/// exchanged from a link, the link's does.
pub(crate) fn drives_full_access(records: &[Record], credential: &Credential) -> bool {
    credential.find(records).is_some_and(|record| {
        record.drives_full_access()
            || (record.scope() == Some(Scope::Triage)
                && !record.parent.is_empty()
                && records
                    .iter()
                    .any(|r| credential_eq(&r.id(), &record.parent) && r.drives_full_access()))
    })
}
/// Slide a live device session's expiry forward. Writes at most once a day
/// per session; answers the record as it now stands, or `None` when the
/// secret is not a live device session.
pub fn refresh_session(path: &Path, secret: &str) -> Result<Option<Record>> {
    refresh_record(path, find(&load(path)?, secret).cloned())
}
fn refresh_record(path: &Path, current: Option<Record>) -> Result<Option<Record>> {
    let now = chrono::Utc::now();
    let Some(record) = current.filter(Record::is_session) else {
        return Ok(None);
    };
    let fresh = chrono::DateTime::parse_from_rfc3339(&record.expires).is_ok_and(|at| {
        at.with_timezone(&chrono::Utc) - now
            > chrono::Duration::from_std(SESSION_TTL - SESSION_SLIDE_AFTER).expect("bounded")
    });
    if fresh {
        return Ok(Some(record));
    }
    let id = record.id();
    update_records(path, |records| {
        let Some(found) = records
            .iter_mut()
            .find(|r| r.is_session() && credential_eq(&r.token_hash, &id))
        else {
            return Ok(None);
        };
        if found.expired(now) {
            return Ok(None);
        }
        found.expires = session_expiry(now);
        Ok(Some(found.clone()))
    })
}
/// Remove the records `select` picks and every device session exchanged from
/// one of them. Answers the records the selector picked.
pub(crate) fn remove_with_sessions(
    records: &mut Vec<Record>,
    select: impl Fn(&Record) -> bool,
) -> Vec<Record> {
    let (removed, kept): (Vec<_>, Vec<_>) =
        std::mem::take(records).into_iter().partition(|r| select(r));
    let ids: Vec<String> = removed.iter().map(Record::id).collect();
    *records = kept
        .into_iter()
        .filter(|r| r.parent.is_empty() || !ids.contains(&r.parent))
        .collect();
    removed
}

pub fn mint(path: &Path, scope: Scope, label: &str) -> Result<Record> {
    let record = new_record(scope, label)?;
    update_records(path, |records| {
        records.push(record.clone());
        Ok(record)
    })
}

/// Revoke one record by its bearer or by its id (`workspacer token list`
/// prints both prefixes), with every device session exchanged from it.
pub fn revoke(path: &Path, reference: &str) -> Result<Record> {
    let reference = reference.trim();
    if reference.len() < 8 {
        bail!(
            "token reference too short (give the full token or id, or at least 8 leading characters)"
        );
    }
    update_records(path, |records| {
        let matching = |r: &Record| {
            (!r.token.is_empty() && r.token.starts_with(reference)) || r.id().starts_with(reference)
        };
        match records.iter().filter(|r| matching(r)).count() {
            1 => {}
            0 => bail!("no matching token"),
            _ => bail!("prefix matches more than one token"),
        }
        Ok(remove_with_sessions(records, matching).remove(0))
    })
}

/// The token-store key that says which linked hub holds a credential this
/// hub minted: `{"name": <this hub's link name>, "credential": <the
/// fingerprint of the credential that link presents>}`. Written only by the
/// owner (`workspacer token bind-peer`, or `token create --peer`), never by
/// a caller.
pub const PEER_LINK: &str = "peerLink";

/// A credential's [`PEER_LINK`] binding: the hub that holds it is the one
/// this hub reaches through the link presenting `credential` (named `name`
/// when it was bound).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerLink {
    pub name: String,
    pub credential: String,
}

impl Record {
    /// A dedicated credential the owner minted, not a session's, a pairing's
    /// (`Remote Control: `) or one carrying a role.
    pub fn is_dedicated(&self) -> bool {
        !self.label.starts_with("session:")
            && !self.label.starts_with("Remote Control: ")
            && !self
                .metadata
                .get("role")
                .is_some_and(|role| !role.is_null() && role != "")
    }

    /// Why this credential cannot be bound to a linked hub, if it cannot:
    /// only a live, dedicated credential a Peer could hold is bindable.
    pub fn unbindable(&self, now: chrono::DateTime<chrono::Utc>) -> Option<&'static str> {
        if self.is_session() || !self.parent.is_empty() {
            Some("a paired device's credential cannot be bound to a linked hub")
        } else if !self.is_dedicated() {
            Some("a session's, pairing's or role credential cannot be bound to a linked hub")
        } else if self.facade_authority {
            Some("a facade service credential cannot be bound to a linked hub")
        } else if self.scope() == Some(Scope::Provider) {
            Some("a provider credential cannot be bound to a linked hub")
        } else if self.expired(now) {
            Some("an expired credential cannot be bound to a linked hub")
        } else {
            None
        }
    }

    fn set_peer_link(&mut self, link: Option<PeerLink>) {
        match link {
            Some(link) => {
                self.metadata.insert(
                    PEER_LINK.into(),
                    serde_json::json!({"name": link.name, "credential": link.credential}),
                );
            }
            None => {
                self.metadata.remove(PEER_LINK);
            }
        }
    }

    /// The owner's binding of this credential to one of this hub's links.
    pub fn peer_link(&self) -> Option<PeerLink> {
        let link = self.metadata.get(PEER_LINK)?;
        let name = link["name"].as_str()?.trim();
        let credential = link["credential"].as_str()?.trim();
        (!name.is_empty() && credential.len() == 64).then(|| PeerLink {
            name: name.to_owned(),
            credential: credential.to_owned(),
        })
    }
}

/// Bind (or, with `None`, unbind) the credential `reference` names (a full
/// token, or a token or id prefix as `revoke` takes) to the linked hub that
/// holds it. A paired device's session is never a Peer's credential.
pub fn bind_peer(path: &Path, reference: &str, link: Option<PeerLink>) -> Result<Record> {
    change_record(path, reference, |record| {
        // Unbinding is always allowed, so a wrong binding can be removed.
        if link.is_some()
            && let Some(reason) = record.unbindable(chrono::Utc::now())
        {
            bail!("{reason}");
        }
        record.set_peer_link(link);
        Ok(())
    })
}

/// Let the linked hub that holds the credential `reference` names show and use
/// this machine's agents' browsers, or no longer.
pub fn let_show_browsers(path: &Path, reference: &str, allowed: bool) -> Result<Record> {
    change_record(path, reference, |record| record.set_shows_browsers(allowed))
}

/// Change the one record `reference` names, in one store write.
fn change_record(
    path: &Path,
    reference: &str,
    change: impl FnOnce(&mut Record) -> Result<()>,
) -> Result<Record> {
    let reference = reference.trim();
    if reference.len() < 8 {
        bail!(
            "token reference too short (give the full token or id, or at least 8 leading characters)"
        );
    }
    update_records(path, |records| {
        let matching: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                (!r.token.is_empty() && r.token.starts_with(reference))
                    || r.id().starts_with(reference)
            })
            .map(|(index, _)| index)
            .collect();
        let index = match matching.as_slice() {
            [index] => *index,
            [] => bail!("no matching token"),
            _ => bail!("prefix matches more than one token"),
        };
        let record = &mut records[index];
        change(record)?;
        Ok(record.clone())
    })
}

/// Mint a credential already bound to the linked hub that will hold it, in
/// the same store write: a refused binding mints nothing.
pub fn mint_bound(
    path: &Path,
    scope: Scope,
    label: &str,
    link: Option<PeerLink>,
    drives_full_access: bool,
    shows_browsers: bool,
) -> Result<Record> {
    let mut record = new_record(scope, label)?;
    if shows_browsers {
        record.set_shows_browsers(true)?;
    }
    if drives_full_access {
        record.allow_full_access()?;
    }
    if link.is_some()
        && let Some(reason) = record.unbindable(chrono::Utc::now())
    {
        bail!("{reason}");
    }
    record.set_peer_link(link);
    update_records(path, |records| {
        records.push(record.clone());
        Ok(record)
    })
}

pub fn fingerprint(token: &str) -> String {
    if token.is_empty() {
        return String::new();
    }
    // Same full SHA-256 identity used by the Go bus, never the bearer.
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

/// Match the Go facade's constant-time bearer comparison. Callers retain
/// responsibility for deciding whether an empty credential is permitted.
pub(crate) fn credential_eq(expected: &str, presented: &str) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(expected.as_bytes().ct_eq(presented.as_bytes()))
}

/// Read through each lookup so replacement/deletion/corruption revokes rather
/// than preserving an earlier grant. A cache can be added without changing policy.
#[derive(Clone)]
pub struct Store {
    pub path: PathBuf,
}
impl Store {
    pub fn lookup(&self, token: &str) -> Option<Record> {
        find(&load(&self.path).ok()?, token).cloned()
    }
}
/// The record `Store::lookup` would return, from records already loaded.
/// The newest record `token` presents, if it is live: not expired and, for a
/// device session exchanged from a pairing, that pairing still stored and live.
pub(crate) fn find<'a>(records: &'a [Record], token: &str) -> Option<&'a Record> {
    if token.is_empty() {
        return None;
    }
    let digest = fingerprint(token);
    records
        .iter()
        .rev()
        .find(|r| r.presents(token, &digest))
        .filter(|r| live(records, r))
}
/// Not expired, nor (for a device session exchanged from a pairing) is that
/// pairing gone or expired.
fn live(records: &[Record], record: &Record) -> bool {
    let now = chrono::Utc::now();
    !record.expired(now)
        && (record.parent.is_empty()
            || records.iter().any(|p| {
                p.parent.is_empty() && !p.expired(now) && credential_eq(&p.id(), &record.parent)
            }))
}

/// Operator-facing refusal context only; never serialize a credential Record
/// or return these details to the HTTP caller. Labels remain bounded and JSON
/// encoding at the log site escapes newlines/control characters.
pub(crate) fn scoped_diagnostic(
    host_token: &str,
    path: Option<&Path>,
    token: &str,
) -> Option<Value> {
    if token.is_empty() || (!host_token.is_empty() && credential_eq(host_token, token)) {
        return None;
    }
    let record = Store {
        path: path?.to_owned(),
    }
    .lookup(token)?;
    let scope = record.scope()?;
    let mut label = record.label.chars().take(128).collect::<String>();
    if record.label.chars().count() > 128 {
        label.push('…');
    }
    if label.is_empty() {
        label = "(unlabelled)".into();
    }
    Some(serde_json::json!({"scope":scope.name(),"label":label,"tokenId":fingerprint(token)}))
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    #[test]
    fn scoped_refusal_hint_contains_only_bounded_label_scope_and_fingerprint() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tokens.json");
        let mut record = Record {
            token: "secret-scoped-fixture".into(),
            scope: "operator".into(),
            label: "fly-node".into(),
            ..Default::default()
        };
        record
            .metadata
            .insert("private".into(), serde_json::json!("must-not-copy"));
        save(&path, &[record.clone()]).unwrap();
        let hint = scoped_diagnostic("host", Some(&path), &record.token).unwrap();
        assert_eq!(
            hint,
            serde_json::json!({"scope":"operator","label":"fly-node","tokenId":fingerprint(&record.token)})
        );
        for token in ["host", "unknown", ""] {
            assert!(scoped_diagnostic("host", Some(&path), token).is_none());
        }
        assert!(scoped_diagnostic("host", None, &record.token).is_none());
        record.label = "\n".repeat(1000);
        save(&path, &[record.clone()]).unwrap();
        let hint = scoped_diagnostic("host", Some(&path), &record.token).unwrap();
        assert_eq!(hint["label"].as_str().unwrap().chars().count(), 129);
        assert!(hint.to_string().len() < 1024);
        assert!(!hint.to_string().contains(&record.token));
        record.label.clear();
        save(&path, &[record.clone()]).unwrap();
        assert_eq!(
            scoped_diagnostic("host", Some(&path), &record.token).unwrap()["label"],
            "(unlabelled)"
        );
    }
}

#[derive(Deserialize)]
struct Vocabulary {
    scopes: BTreeMap<String, Vec<String>>,
    topics: Vec<Topic>,
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Topic {
    pattern: String,
    disposition: String,
    method: String,
    publisher: String,
}
fn vocabulary() -> &'static Vocabulary {
    static VOCABULARY: OnceLock<Vocabulary> = OnceLock::new();
    VOCABULARY.get_or_init(|| {
        serde_json::from_str(include_str!("../assets/hub-vocabulary.json"))
            .expect("validated hub vocabulary")
    })
}
pub(crate) fn spawn_keys() -> &'static [String] {
    // Live provider key ownership is independent of the historical Go snapshot.
    // Reserved spellings reject aliases; they confer no launch authority.
    #[derive(Deserialize)]
    struct SpawnKeys {
        keys: Vec<String>,
    }
    static KEYS: OnceLock<SpawnKeys> = OnceLock::new();
    &KEYS
        .get_or_init(|| {
            serde_json::from_str(include_str!("../../../contracts/spawn-parameter-keys.json"))
                .expect("validated spawn parameter key contract")
        })
        .keys
}
/// Owner-only methods (`ownerMethods` in contracts/desktop-service-methods.json,
/// the methods the Electron app once served as `desktop.*`): only the
/// authenticated, non-federated server owner may call them, whatever scope
/// another token holds.
pub fn owner_service(method: &str) -> bool {
    owner_methods().any(|name| name == method)
}
/// Every owner-only method (see [`owner_service`]).
pub fn owner_methods() -> impl Iterator<Item = &'static str> {
    static METHODS: OnceLock<Vec<String>> = OnceLock::new();
    METHODS
        .get_or_init(|| {
            let manifest: Value = serde_json::from_str(include_str!(
                "../../../contracts/desktop-service-methods.json"
            ))
            .expect("validated owner method manifest");
            manifest["ownerMethods"]
                .as_array()
                .expect("owner methods")
                .iter()
                .map(|method| method.as_str().expect("owner method name").to_owned())
                .collect()
        })
        .iter()
        .map(String::as_str)
}
/// The methods that speak for the user, to other people: each call needs the
/// user's own click. The owner's authority is not enough, since the hub's
/// services hold it too and act for agents (a job an agent proposed, a queued
/// item). They are all owner-only methods; the other owner-only methods only
/// read, or change something on this machine.
///
/// A method that lets an agent's proposal through is one of these.
pub const PERSONAL_METHODS: &[&str] = &[
    workspacer_kernel::vocabulary::methods::PR_SUBMIT_REVIEW,
    workspacer_kernel::vocabulary::methods::PR_MERGE,
    workspacer_kernel::vocabulary::methods::PR_MARK_READY,
    workspacer_kernel::vocabulary::methods::TICKETS_COMMENT,
    workspacer_kernel::vocabulary::methods::TICKETS_TRANSITION,
    workspacer_kernel::vocabulary::methods::TICKETS_CREATE,
    workspacer_kernel::vocabulary::methods::TICKETS_EDIT_PROPOSAL,
    workspacer_kernel::vocabulary::methods::TICKETS_APPROVE_PROPOSAL,
    workspacer_kernel::vocabulary::methods::TICKETS_REJECT_PROPOSAL,
    workspacer_kernel::vocabulary::methods::TICKETS_RESOLVE_PROPOSAL,
    // Who else may approve for the user is the user's to say.
    workspacer_kernel::vocabulary::methods::REMOTE_SET_TICKET_APPROVALS,
    workspacer_kernel::vocabulary::methods::REMOTE_SET_SITE_APPROVALS,
    // An agent hears of a ticket's changes only where the user wants it to.
    workspacer_kernel::vocabulary::methods::SESSIONS_SET_REFERENCE_NOTIFY,
    // An agent's browser opens a new site only when the user says so.
    workspacer_kernel::vocabulary::methods::BROWSER_DECIDE_SITE,
    // How long the record of what agents did is kept, and where copies go.
    workspacer_kernel::vocabulary::methods::CHATS_RETENTION,
    workspacer_kernel::vocabulary::methods::CHATS_RETENTION_PREVIEW,
    workspacer_kernel::vocabulary::methods::CHATS_SET_RETENTION,
    workspacer_kernel::vocabulary::methods::CHATS_BACKUP,
    workspacer_kernel::vocabulary::methods::CHATS_IMPORT_BACKUP,
];
/// Whether only the user in person may call `method` (see
/// [`PERSONAL_METHODS`]), by the name it has today or an earlier one, here or
/// on a peer hub (`hub:<peer>/<method>`).
pub fn personal(method: &str) -> bool {
    is_personal(method, PERSONAL_METHODS)
}
fn is_personal(method: &str, personal: &[&str]) -> bool {
    let bare = method
        .strip_prefix("hub:")
        .and_then(|rest| rest.split_once('/'))
        .map_or(method, |(_, bare)| bare);
    crate::retired::current(bare).is_some_and(|method| personal.contains(&method))
}
fn topic_spec(topic: &str) -> Option<&'static Topic> {
    let rows = &vocabulary().topics;
    // The Go registry chooses exact names before wildcard patterns.
    rows.iter().find(|r| r.pattern == topic).or_else(|| {
        rows.iter().find(|r| {
            r.pattern
                .strip_suffix('*')
                .is_some_and(|p| topic.starts_with(p))
        })
    })
}

#[derive(Clone)]
pub(crate) enum Kind {
    Host,
    Scoped(Record),
    Plugin { id: String, provides: Vec<String> },
}
#[derive(Clone)]
pub(crate) struct Identity {
    pub kind: Kind,
    pub token_id: String,
    pub federated: bool,
}
impl Identity {
    pub(crate) fn provider_caller(&self, connection_id: u64) -> crate::protocol::ProviderCaller {
        crate::protocol::ProviderCaller {
            version: 1,
            connection_id,
            scope: self.scope().into(),
            authenticated_host: self.authenticated_host(),
            federated: self.federated,
            plugin_id: self.plugin_id().into(),
            token_id: self.token_id.clone(),
            may_assert_session: self.may_assert_session(),
            // Set by the broker, for the calls it verified it for.
            ticket_decider: String::new(),
            drives_full_access: None,
        }
    }
    /// Called only by the host-owned authenticated provider relay. There is no
    /// wire operation which can create this local connection identity.
    pub(crate) fn from_provider_caller(proof: crate::protocol::ProviderCaller) -> Result<Self> {
        anyhow::ensure!(
            proof.version == 1 && proof.connection_id > 0,
            "unsupported provider caller context"
        );
        anyhow::ensure!(
            proof.token_id.is_empty()
                || (proof.token_id.len() == 64
                    && proof
                        .token_id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))),
            "invalid provider caller fingerprint"
        );
        anyhow::ensure!(
            proof.ticket_decider.is_empty()
                || (proof.scope == "operator"
                    && proof.token_id.len() == 64
                    && !proof.authenticated_host
                    && !proof.federated
                    && !proof.may_assert_session
                    && proof.plugin_id.is_empty()
                    && proof.ticket_decider.chars().count() <= 80
                    && !proof.ticket_decider.chars().any(char::is_control)),
            "invalid ticket decision authority"
        );
        anyhow::ensure!(
            proof.drives_full_access.is_none() || proof.scope == "triage",
            "invalid full access authority"
        );
        let kind = if !proof.plugin_id.is_empty() {
            anyhow::ensure!(
                proof.plugin_id.len() <= 200
                    && proof.scope.is_empty()
                    && !proof.authenticated_host
                    && !proof.may_assert_session,
                "invalid plugin caller context"
            );
            Kind::Plugin {
                id: proof.plugin_id.clone(),
                provides: Vec::new(),
            }
        } else {
            let scope = Scope::parse(&proof.scope)?;
            anyhow::ensure!(
                scope.name() == proof.scope,
                "noncanonical provider caller scope"
            );
            if proof.authenticated_host {
                anyhow::ensure!(
                    scope == Scope::Operator && !proof.federated && proof.may_assert_session,
                    "invalid owner caller context"
                );
                Kind::Host
            } else {
                anyhow::ensure!(
                    !proof.may_assert_session || (scope == Scope::Operator && !proof.federated),
                    "invalid session attribution authority"
                );
                let mut record = Record {
                    scope: proof.scope.clone(),
                    facade_authority: proof.may_assert_session,
                    ..Record::default()
                };
                // The hub that holds the device's record read it for this call.
                if proof.drives_full_access == Some(true) {
                    record.allow_full_access()?;
                }
                Kind::Scoped(record)
            }
        };
        let identity = Self {
            kind,
            token_id: proof.token_id,
            federated: proof.federated,
        };
        anyhow::ensure!(
            identity.authenticated_host() == proof.authenticated_host
                && identity.may_assert_session() == proof.may_assert_session,
            "inconsistent provider caller context"
        );
        Ok(identity)
    }
    pub(crate) fn may_assert_session(&self) -> bool {
        if !self.trusted() || self.federated || !self.plugin_id().is_empty() {
            return false;
        }
        match &self.kind {
            Kind::Host => true,
            Kind::Scoped(record) => {
                record.facade_authority && record.scope() == Some(Scope::Operator)
            }
            _ => false,
        }
    }
    /// The agent session whose own credential this is.
    pub(crate) fn session(&self) -> Option<&str> {
        match &self.kind {
            Kind::Scoped(record) if !self.federated => record
                .label
                .strip_prefix("session:")
                .map(str::trim)
                .filter(|id| !id.is_empty()),
            _ => None,
        }
    }
    pub fn host(token: &str) -> Self {
        Self {
            kind: Kind::Host,
            token_id: fingerprint(token),
            federated: false,
        }
    }
    pub fn scope(&self) -> &str {
        match &self.kind {
            Kind::Host => "operator",
            Kind::Scoped(r) => &r.scope,
            Kind::Plugin { .. } => "",
        }
    }
    pub fn trusted(&self) -> bool {
        matches!(&self.kind, Kind::Host)
            || matches!(&self.kind, Kind::Scoped(r) if r.scope() == Some(Scope::Operator))
    }
    pub fn authenticated_host(&self) -> bool {
        matches!(self.kind, Kind::Host) && !self.federated
    }
    pub fn plugin_id(&self) -> &str {
        match &self.kind {
            Kind::Plugin { id, .. } => id,
            _ => "",
        }
    }
    pub fn methods(&self) -> Vec<String> {
        match &self.kind {
            Kind::Host => vec!["*".into()],
            Kind::Scoped(r) => r.scope().map(|s| s.methods().to_vec()).unwrap_or_default(),
            Kind::Plugin { .. } => vec![],
        }
    }
    pub fn may_call(&self, method: &str) -> bool {
        // No `desktop.*` method remains; one a provider registers anyway is
        // nobody's to call.
        if method.starts_with("desktop.") {
            return false;
        }
        if owner_service(method) {
            return self.authenticated_host();
        }
        if method == "files.receiveUpload" {
            return self.authenticated_host();
        } // widened only with upload receiver integration
        self.trusted()
            || match &self.kind {
                Kind::Scoped(r) => r
                    .scope()
                    .is_some_and(|s| s.methods().iter().any(|p| matches(p, method))),
                Kind::Plugin { .. } => true,
                _ => false,
            }
    }
    pub fn may_provide(&self, method: &str) -> bool {
        self.trusted()
            || match &self.kind {
                Kind::Scoped(r) => r.provides().iter().any(|p| matches(p, method)),
                Kind::Plugin { id, provides } => {
                    method.starts_with(&format!("{id}."))
                        && provides.iter().any(|p| matches(p, method))
                }
                _ => false,
            }
    }
    pub fn may_publish(&self, topic: &str) -> bool {
        // Only the hub says what its browsers show: an agent must not be able to
        // forge a page or a question in the user's pane.
        if topic.starts_with("browser.") {
            return self.authenticated_host();
        }
        if topic.starts_with("agent.dispatch.") {
            return topic == "agent.dispatch.update"
                && !self.federated
                && (self.authenticated_host()
                    || (self.scope() == "provider" && self.may_provide("launch.spawn")));
        }
        if self.trusted() {
            return true;
        }
        if let Some(spec) = topic_spec(topic) {
            return !spec.publisher.is_empty() && self.may_provide(&spec.publisher);
        }
        // An unregistered topic is a plugin's to publish, except one an
        // earlier release published (`agent.snapshot`, `notify.post`,
        // `sessions.stateChanged`, ...): a consumer written against that
        // release would take a forged one for the hub's.
        if crate::retired::is_retired_topic(topic) {
            return false;
        }
        matches!(self.kind, Kind::Plugin { .. })
    }
    /// A linked hub allowed to show agents' browsers when it connected. The
    /// broker drops the connection when that changes, and reads the record
    /// again for each call.
    fn shows_browsers(&self) -> bool {
        self.federated && matches!(&self.kind, Kind::Scoped(record) if record.shows_browsers())
    }
    /// Whether this event may go to this connection for what it holds. Its
    /// topic is allowed already ([`Self::may_consume`]).
    pub fn may_receive(&self, event: &crate::protocol::Event) -> bool {
        !self.federated
            || event.topic != workspacer_kernel::events::BROWSER_CHANGED
            || event
                .data
                .as_ref()
                .and_then(|data| data["sessionId"].as_str())
                .is_some_and(linkable_browser)
    }
    pub fn may_consume(&self, topic: &str) -> bool {
        // What a built-in browser shows is the owner's to see, not every
        // agent's (whose operator token is otherwise trusted), and a linked
        // hub's that the owner let show agents' browsers.
        if topic.starts_with("browser.") {
            return self.authenticated_host()
                || (self.shows_browsers()
                    && (topic == workspacer_kernel::events::BROWSER_CHANGED
                        || browser_shown(topic).is_some_and(linkable_browser)));
        }
        if topic.starts_with("agent.dispatch.") && topic != "agent.dispatch.update" {
            return self.authenticated_host();
        }
        // A linked machine's terminal, shown here: for this hub's own users.
        // Another hub asks that machine itself (one hop), and a plugin's
        // consent is for this machine.
        if topic.starts_with("pty.bytes.hub:") && (self.federated || !self.plugin_id().is_empty()) {
            return false;
        }
        if self.trusted() {
            return true;
        }
        if self.scope() == "provider" {
            return false;
        }
        let spec = topic_spec(topic);
        match &self.kind {
            Kind::Scoped(_) => spec.is_some_and(|s| match s.disposition.as_str() {
                "guarded-by-capability" => self.may_call(&s.method),
                "host-only" => false,
                "open-by-decision" => true,
                _ => false,
            }),
            Kind::Plugin { .. } => spec.is_none_or(|s| s.disposition != "host-only"),
            _ => false,
        }
    }
}

#[cfg(test)]
mod desktop_contract_tests {
    use super::*;

    #[test]
    fn only_the_owner_receives_what_a_browser_shows() {
        let agent = Identity {
            kind: Kind::Scoped(Record {
                scope: "operator".into(),
                label: "session:worker".into(),
                facade_authority: true,
                ..Record::default()
            }),
            token_id: String::new(),
            federated: false,
        };
        assert!(agent.trusted());
        for topic in [
            "browser.changed",
            "browser.frame.other",
            "browser.frame.worker",
        ] {
            assert!(Identity::host("host").may_consume(topic));
            assert!(!agent.may_consume(topic), "{topic}");
            assert!(Identity::host("host").may_publish(topic));
            assert!(!agent.may_publish(topic), "{topic}");
        }
    }

    #[test]
    fn a_linked_hub_is_shown_agents_browsers_only_when_the_owner_let_it() {
        let link = |allowed: bool, scope: Scope| {
            let mut record = new_record(scope, "studio").unwrap();
            if allowed {
                record.metadata.insert(SHOWS_BROWSERS.into(), true.into());
            }
            Identity {
                kind: Kind::Scoped(record),
                token_id: String::new(),
                federated: true,
            }
        };
        let changed = |session: &str| {
            crate::protocol::Event::new(
                "browser.changed",
                "hub",
                serde_json::json!({"sessionId": session}),
            )
        };
        let allowed = link(true, Scope::Operator);
        for topic in ["browser.changed", "browser.frame.worker"] {
            assert!(allowed.may_consume(topic), "{topic}");
            assert!(!allowed.may_publish(topic), "{topic}");
            assert!(!link(false, Scope::Operator).may_consume(topic));
            assert!(!link(true, Scope::Triage).may_consume(topic));
            // The same credential used by anything but a link.
            let mut direct = link(true, Scope::Operator);
            direct.federated = false;
            assert!(!direct.may_consume(topic));
            // The host's token is nobody's to give rights to.
            let mut host = Identity::host("host");
            host.federated = true;
            assert!(!host.may_consume(topic));
        }
        // The owner's own browser, one of a third machine, and recordings.
        for topic in [
            "browser.frame._you",
            "browser.frame.hub:other/worker",
            "browser.frame.",
            "browser.recordingsChanged",
        ] {
            assert!(!allowed.may_consume(topic), "{topic}");
        }
        assert!(allowed.may_receive(&changed("worker")));
        assert!(!allowed.may_receive(&changed("_you")));
        assert!(!allowed.may_receive(&changed("hub:other/worker")));
        assert!(Identity::host("host").may_receive(&changed("_you")));
        // No other owner-only method comes with it.
        for method in owner_methods() {
            assert!(!allowed.may_call(method), "{method}");
        }
    }

    #[test]
    fn a_linked_machines_terminal_goes_no_further_than_this_hub() {
        let topic = "pty.bytes.hub:studio/t1";
        let owner = Identity::host("host");
        let mut link = Identity::host("link");
        link.federated = true;
        assert!(owner.may_consume(topic));
        assert!(!link.may_consume(topic));
        assert!(link.may_consume("pty.bytes.t1"));
    }

    /// Every owner-only method is either the user's alone or one the hub's
    /// services may call too. A new one has to be put on a side here.
    #[test]
    fn every_owner_method_is_the_users_alone_or_expressly_not() {
        // Reads, or changes only this machine; nobody else sees a call.
        let shared = [
            "ui.htmlCardDiff",
            "app.diagnose",
            "launch.providerReadiness",
            "ui.downloadProjectIcon",
            "tickets.proposals",
            "browser.list",
            "browser.navigate",
            "browser.watch",
            "browser.unwatch",
            "browser.input",
            "browser.pick",
            "browser.forgetSite",
            "browser.end",
            "browser.recordings",
            "browser.recording",
            "browser.deleteRecordings",
            "boards.open",
            "boards.design",
        ];
        for method in owner_methods() {
            assert_ne!(
                PERSONAL_METHODS.contains(&method),
                shared.contains(&method),
                "{method}"
            );
        }
        for method in PERSONAL_METHODS {
            assert!(owner_service(method), "{method} is not owner-only");
            assert!(personal(method) && personal(&format!("hub:peer/{method}")));
        }
        assert!(!personal("tickets.mine") && !personal("hub:peer/pr.inbox"));
        // An earlier name counts as the method it became.
        assert!(is_personal("agents.close", &["sessions.close"]));
        assert!(is_personal("hub:peer/agents.close", &["sessions.close"]));
    }

    #[test]
    fn desktop_service_manifest_authority_cases() {
        let contract: Value = serde_json::from_str(include_str!(
            "../../../contracts/desktop-service-methods.json"
        ))
        .unwrap();
        for row in contract["authorityCases"].as_array().unwrap() {
            let name = row["identity"].as_str().unwrap();
            let identity = match name {
                "owner" => Identity::host("fixture"),
                "operator" | "facade" | "provider" => Identity {
                    kind: Kind::Scoped(Record {
                        scope: if name == "provider" {
                            "provider"
                        } else {
                            "operator"
                        }
                        .into(),
                        facade_authority: name == "facade",
                        provides: Some(vec!["*".into()]),
                        ..Default::default()
                    }),
                    token_id: String::new(),
                    federated: false,
                },
                _ => panic!("unhandled authority case {name}"),
            };
            for method in contract["ownerMethods"].as_array().unwrap() {
                let method = method.as_str().unwrap();
                assert_eq!(
                    identity.may_call(method),
                    row["owner"].as_bool().unwrap(),
                    "{name}: {method}"
                );
            }
        }
        let mut remote_owner = Identity::host("fixture");
        remote_owner.federated = true;
        for method in contract["ownerMethods"].as_array().unwrap() {
            assert!(!remote_owner.may_call(method.as_str().unwrap()));
        }
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    fn at(offset_days: i64) -> String {
        rfc3339(chrono::Utc::now() + chrono::Duration::days(offset_days))
    }
    fn set_expiry(path: &Path, index: usize, expires: &str) {
        update_records(path, |records| {
            records[index].expires = expires.to_owned();
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn device_sessions_are_hashed_expire_slide_and_die_with_their_parent() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tokens.json");
        let link = mint(&path, Scope::Triage, "Remote Control: triage").unwrap();
        let (secret, session) = mint_session(&path, Scope::Triage, &link.id()).unwrap();
        // Hashed at rest: the secret is nowhere in the store.
        assert!(session.is_session() && session.token.is_empty());
        assert!(!std::fs::read_to_string(&path).unwrap().contains(&secret));
        assert_eq!(session.label, "Remote Control: triage device");
        let records = load(&path).unwrap();
        assert_eq!(find(&records, &secret).unwrap().id(), session.id());
        // The hash itself is not a credential, and neither is a near miss.
        assert!(find(&records, &session.token_hash).is_none());
        assert!(find(&records, &secret[..secret.len() - 1]).is_none());

        // Fresh: refreshing writes nothing. Old enough: it slides 30 days.
        assert_eq!(
            refresh_session(&path, &secret).unwrap().unwrap().expires,
            session.expires
        );
        set_expiry(&path, 1, &at(10));
        let slid = refresh_session(&path, &secret).unwrap().unwrap();
        let left = chrono::DateTime::parse_from_rfc3339(&slid.expires)
            .unwrap()
            .with_timezone(&chrono::Utc)
            - chrono::Utc::now();
        assert!(left.num_days() >= 29, "{left}");

        // Expired, or an expiry nobody can read: refused, and never revived.
        for expires in [at(-1), "not a date".to_owned()] {
            set_expiry(&path, 1, &expires);
            assert!(find(&load(&path).unwrap(), &secret).is_none(), "{expires}");
            assert!(refresh_session(&path, &secret).unwrap().is_none());
        }
        set_expiry(&path, 1, &at(30));
        assert!(find(&load(&path).unwrap(), &secret).is_some());
        // A child whose parent has expired authenticates nothing, even before
        // a revocation got round to removing it.
        set_expiry(&path, 0, &at(-1));
        assert!(find(&load(&path).unwrap(), &secret).is_none());
        set_expiry(&path, 0, "");
        assert!(find(&load(&path).unwrap(), &secret).is_some());
        // Revoking the parent by an id prefix removes the child with it.
        revoke(&path, &link.id()[..12]).unwrap();
        assert!(load(&path).unwrap().is_empty());
        // Sessions are for remote users only.
        assert!(mint_session(&path, Scope::Provider, "").is_err());
    }
    #[test]
    fn minting_a_session_prunes_sessions_that_can_never_work_again() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tokens.json");
        let link = mint(&path, Scope::Triage, "Remote Control: triage").unwrap();
        let ordinary = mint(&path, Scope::View, "Remote Control: view").unwrap();
        let (_, expired) = mint_session(&path, Scope::Operator, "").unwrap();
        let (_, orphan) = mint_session(&path, Scope::Triage, &link.id()).unwrap();
        let (_, live) = mint_session(&path, Scope::Triage, "").unwrap();
        update_records(&path, |records| {
            for r in records.iter_mut() {
                if r.id() == expired.id() {
                    r.expires = at(-1);
                }
            }
            // The link the orphan came from is gone.
            records.retain(|r| r.id() != link.id());
            Ok(())
        })
        .unwrap();
        // An expired ordinary record is not a session: never pruned here.
        set_expiry(&path, 0, &at(-1));
        let (_, fresh) = mint_session(&path, Scope::View, "").unwrap();
        let ids: Vec<String> = load(&path).unwrap().iter().map(Record::id).collect();
        assert!(ids.contains(&ordinary.id()));
        assert!(ids.contains(&live.id()) && ids.contains(&fresh.id()));
        assert!(!ids.contains(&expired.id()), "expired session pruned");
        assert!(!ids.contains(&orphan.id()), "orphaned session pruned");
    }
}

#[cfg(test)]
mod peer_binding_tests {
    use super::*;

    fn link() -> PeerLink {
        PeerLink {
            name: "desk".into(),
            credential: fingerprint("desk-out"),
        }
    }

    #[test]
    fn only_a_live_dedicated_credential_is_bound_to_a_linked_hub() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("tokens.json");
        let plain = mint(&path, Scope::Operator, "for desk").unwrap();
        let session_label = mint(&path, Scope::Operator, "session:worker-1").unwrap();
        let pairing = mint(&path, Scope::Triage, "Remote Control: phone").unwrap();
        let provider = mint(&path, Scope::Provider, "relay").unwrap();
        let role = mint(&path, Scope::Operator, "worker").unwrap();
        let facade = mint(&path, Scope::Operator, "facade").unwrap();
        let expired = mint(&path, Scope::Operator, "old").unwrap();
        update_records(&path, |records| {
            for record in records.iter_mut() {
                if record.id() == role.id() {
                    record
                        .metadata
                        .insert("role".into(), serde_json::json!("worker"));
                }
                if record.id() == facade.id() {
                    record.facade_authority = true;
                }
                if record.id() == expired.id() {
                    record.expires = rfc3339(chrono::Utc::now() - chrono::Duration::days(1));
                }
            }
            Ok(())
        })
        .unwrap();
        for (record, why) in [
            (&session_label, "session"),
            (&pairing, "pairing"),
            (&provider, "provider"),
            (&role, "role"),
            (&facade, "facade"),
            (&expired, "expired"),
        ] {
            let error = bind_peer(&path, &record.id(), Some(link()))
                .err()
                .expect(why);
            assert!(
                error.to_string().contains("cannot be bound"),
                "{why}: {error}"
            );
        }
        assert!(
            load(&path)
                .unwrap()
                .iter()
                .all(|record| record.peer_link().is_none())
        );
        // Unbinding is always allowed.
        bind_peer(&path, &facade.id(), None).unwrap();
        let bound = bind_peer(&path, &plain.id(), Some(link())).unwrap();
        assert_eq!(bound.peer_link(), Some(link()));
        // Minting bound refuses what binding refuses, and writes nothing.
        let before = load(&path).unwrap().len();
        assert!(
            mint_bound(
                &path,
                Scope::Provider,
                "relay 2",
                Some(link()),
                false,
                false
            )
            .map(|_| ())
            .is_err()
        );
        assert_eq!(load(&path).unwrap().len(), before);
        let minted = mint_bound(
            &path,
            Scope::Operator,
            "for desk 2",
            Some(link()),
            false,
            false,
        )
        .unwrap();
        let stored = load(&path)
            .unwrap()
            .into_iter()
            .find(|record| record.id() == minted.id())
            .unwrap();
        assert_eq!(stored.peer_link(), Some(link()));
    }
}
