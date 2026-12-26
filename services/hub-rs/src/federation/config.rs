//! The owner's peer editor: the rows of `peers.json` and the token files
//! they name.
//!
//! The editor never reads or returns a credential to its caller. A row it
//! adds names its token by `tokenFile`, a file in the same directory as
//! `peers.json` (the user's config directory), so the token itself never
//! crosses the bus. A row written by hand may still carry an inline `token`;
//! the editor keeps such rows as they are and only says that one is set.
//! Every write replaces the file atomically with mode 0600 and then applies
//! the new peer set to the running links (see [`super::Reloader`]).
use super::{Peer, PeerInfo, Reloader};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use workspacer_kernel::methods;

/// The longest token a token file may hold.
pub const MAX_TOKEN_BYTES: usize = 4096;
const MAX_URL_BYTES: usize = 2048;
const MAX_PATH_BYTES: usize = 1024;

/// This hub's own files in the config directory: its pairing identity,
/// trust list and port, and the stores beside them. None is ever a peer's
/// token, and naming one would send this hub's secret (or a store's
/// contents) to the peer.
const OWN_FILES: &[&str] = &[
    "remote-token",
    // The legacy owner credential: migration copies it to `remote-token`
    // but leaves it in place, and its name ends in `.token`.
    "hub.token",
    "hub-trusted-hosts",
    "hub-port",
    "peers.json",
    "tokens.json",
    "pairing-codes.json",
    "vapid.json",
    "push-subscriptions.json",
    "remote-server.json",
    "config.yaml",
];

/// Extensions of the hub's stores (JSON, journals, YAML, SQLite, locks): a
/// token file is a plain file holding one token, never one of these.
const STORE_EXTENSIONS: &[&str] = &[
    "json", "jsonl", "yaml", "yml", "db", "db-wal", "db-shm", "sqlite", "lock",
];

/// The rows of `peers.json` as written, unknown keys and all; a missing file
/// (or `null`) has none.
pub fn read_rows(path: &Path) -> Result<Vec<Value>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let rows = serde_json::from_slice::<Option<Vec<Value>>>(&bytes)
        .context("peers file is not a JSON array of peers")?
        .unwrap_or_default();
    ensure!(
        rows.iter().all(Value::is_object),
        "peers file is not a JSON array of peers"
    );
    Ok(rows)
}

/// Replace `peers.json` in one step, readable by its owner only.
pub fn write_rows(path: &Path, rows: &[Value]) -> Result<()> {
    crate::services::platform::atomic_json(path, &Value::Array(rows.to_vec()), true)
}

/// The directory token files must live in: the one holding `peers.json`.
pub fn directory(peers_file: &Path) -> PathBuf {
    match peers_file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// The token file a row names (`tokenFile`), when it names one.
pub fn token_file(row: &Value) -> Option<String> {
    row.get("tokenFile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|file| !file.is_empty())
        .map(str::to_owned)
}

/// Where `raw` points, refused unless it is an existing file inside
/// `directory`. A relative path is read from `directory`.
pub fn resolve_token_file(directory: &Path, raw: &str) -> Result<PathBuf> {
    let raw = raw.trim();
    ensure!(!raw.is_empty(), "choose a token file");
    ensure!(
        raw.len() <= MAX_PATH_BYTES && !raw.chars().any(char::is_control),
        "the token file path is too long or contains control characters"
    );
    let base = std::fs::canonicalize(directory)
        .map_err(|_| anyhow!("the config directory cannot be read"))?;
    let named = Path::new(raw);
    let path = if named.is_absolute() {
        named.to_path_buf()
    } else {
        base.join(named)
    };
    let path = std::fs::canonicalize(&path)
        .map_err(|_| anyhow!("the token file does not exist or cannot be read"))?;
    ensure!(
        path != base && path.starts_with(&base),
        "the token file must be inside the config directory ({})",
        base.display()
    );
    ensure!(path.is_file(), "the token file is not a file");
    // Checked on the resolved path, so a link to a store is refused too.
    // Case-insensitive: on a case-insensitive file system `Peers.JSON` is
    // the same file.
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let store = name.starts_with('.')
        || OWN_FILES.contains(&name.as_str())
        || name
            .rsplit_once('.')
            .is_some_and(|(_, extension)| STORE_EXTENSIONS.contains(&extension));
    ensure!(
        !store,
        "the token file names one of this hub's own files ({name}); use a file holding the peer's token alone"
    );
    Ok(path)
}

/// The token `raw` holds: one line of visible characters, at most
/// [`MAX_TOKEN_BYTES`]. Errors never quote the file's contents.
pub fn read_token_file(directory: &Path, raw: &str) -> Result<String> {
    let path = resolve_token_file(directory, raw)?;
    let size = std::fs::metadata(&path)
        .map_err(|_| anyhow!("the token file cannot be read"))?
        .len();
    ensure!(
        size <= MAX_TOKEN_BYTES as u64 + 2,
        "the token file is too large to hold a token"
    );
    let bytes = std::fs::read(&path).map_err(|_| anyhow!("the token file cannot be read"))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| anyhow!("the token file is not text"))?;
    let token = text.trim();
    ensure!(!token.is_empty(), "the token file is empty");
    ensure!(
        token.len() <= MAX_TOKEN_BYTES && token.chars().all(|c| c.is_ascii_graphic()),
        "the token file must hold the token alone, on one line"
    );
    Ok(token.to_owned())
}

/// A hub answers its bus at `/bus`, so an address with no path means that.
pub(super) fn default_path(url: &mut url::Url) {
    if matches!(url.path(), "" | "/") {
        url.set_path("/bus");
    }
}

/// A peer URL as the link dials it. `http(s)://` is the address a hub is
/// shared at; its bus is `ws(s)://` on the same host. Either is at `/bus`
/// unless the URL names a path. Credentials belong in a token file, so a URL carrying
/// a user, password, query or fragment is refused.
pub fn normalize_url(raw: &str) -> Result<String> {
    let raw = raw.trim();
    ensure!(!raw.is_empty(), "enter the peer's address");
    ensure!(
        raw.len() <= MAX_URL_BYTES && !raw.chars().any(char::is_control),
        "the peer URL is too long or contains control characters"
    );
    let mut url = url::Url::parse(raw).map_err(|_| anyhow!("the peer URL is not a valid URL"))?;
    match url.scheme() {
        "ws" | "wss" => {}
        "http" | "https" => {
            let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
            url.set_scheme(scheme)
                .map_err(|_| anyhow!("the peer URL is not a valid URL"))?;
        }
        _ => bail!("the peer URL must start with ws://, wss://, http:// or https://"),
    }
    ensure!(url.host_str().is_some(), "the peer URL needs a host");
    default_path(&mut url);
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "put the peer's token in a token file, not in the URL"
    );
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "the peer URL must not carry a query or fragment"
    );
    Ok(url.into())
}

/// Only the server owner's own connection may read or change the peer set:
/// never a scoped token (whatever its scope), a peer hub's link, a plugin or
/// a call relayed from another hub. Saved peers carry credentials that
/// authorize later calls on other machines.
pub(crate) fn require_owner(caller: &crate::Caller, what: &str) -> Result<()> {
    if !caller.authenticated_host
        || !caller.trusted
        || caller.federated
        || caller.scope != "operator"
        || !caller.plugin_id.is_empty()
        || caller.relay_scope.is_some()
    {
        bail!("{what} requires the server owner");
    }
    Ok(())
}

/// The editor's state: the file, the peers configured elsewhere (options and
/// a paired worker, which the file may not shadow), and the running links.
struct Editor {
    /// `None`: the hub runs without a peers file (its links come from its
    /// options only), so there is nothing to edit.
    file: Option<PathBuf>,
    extras: Vec<Peer>,
    reloader: Reloader,
    /// One read-change-write at a time.
    write: tokio::sync::Mutex<()>,
}

impl Editor {
    fn file(&self) -> Result<&Path> {
        self.file.as_deref().ok_or_else(|| {
            anyhow!("this hub runs without a peers file; its linked machines come from how it was started")
        })
    }

    fn document(&self) -> Result<Value> {
        let rows = read_rows(self.file()?)?;
        let directory = directory(self.file()?);
        let live: HashMap<String, PeerInfo> = self
            .reloader
            .peers()
            .into_iter()
            .map(|peer| (peer.name.clone(), peer))
            .collect();
        let peers: Vec<Value> = rows
            .iter()
            .map(|row| {
                let text = |key: &str| row[key].as_str().unwrap_or_default().trim().to_owned();
                let name = text("name");
                let mut out = json!({
                    "name": name,
                    "url": text("url"),
                    "dispatch": row["dispatch"] == true,
                    "inlineToken": row["token"].as_str().is_some_and(|t| !t.trim().is_empty()),
                });
                if let Some(file) = token_file(row) {
                    if let Err(error) = read_token_file(&directory, &file) {
                        out["tokenFileError"] = json!(error.to_string());
                    }
                    out["tokenFile"] = json!(file);
                }
                match live.get(&name) {
                    Some(info) => {
                        out["linked"] = json!(true);
                        out["connected"] = json!(info.connected);
                        if let Some(version) = &info.version {
                            out["version"] = json!(version);
                        }
                        if let Some(error) = &info.error {
                            out["error"] = json!(error);
                        }
                    }
                    None => out["linked"] = json!(false),
                }
                out
            })
            .collect();
        let others: Vec<&str> = self.extras.iter().map(|peer| peer.name.as_str()).collect();
        Ok(json!({
            "configDir": directory,
            "peers": peers,
            "others": others,
        }))
    }

    /// Apply the file as it now is. A failure leaves the file saved and the
    /// running links as they were: the caller says to restart.
    fn reload(&self) -> Result<()> {
        let mut peers = super::load_peers(self.file()?)?;
        peers.extend(self.extras.iter().cloned());
        self.reloader.replace(peers)
    }

    fn saved(&self) -> Result<Value> {
        let applied = self.reload();
        let mut document = self.document()?;
        match applied {
            Ok(()) => document["applied"] = json!(true),
            Err(error) => {
                document["applied"] = json!(false);
                document["applyError"] = json!(format!(
                    "Saved, but the running links were not changed ({error:#}); restart to apply"
                ));
            }
        }
        Ok(document)
    }

    async fn add(&self, params: Value) -> Result<Value> {
        known(&params, &["name", "url", "tokenFile", "dispatch"])?;
        let field = |key: &str| -> Result<String> {
            params
                .get(key)
                .and_then(Value::as_str)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("{key} is required"))
        };
        let name = field("name")?;
        let url = normalize_url(&field("url")?)?;
        let file = field("tokenFile")?;
        let dispatch = match params.get("dispatch") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(dispatch)) => *dispatch,
            Some(_) => bail!("dispatch must be true or false"),
        };
        let token = read_token_file(&directory(self.file()?), &file)?;
        let peer = Peer {
            name: name.clone(),
            url: url.clone(),
            token,
            dispatch,
        };
        peer.validate()?;
        let _write = self.write.lock().await;
        let mut rows = read_rows(self.file()?)?;
        let taken = rows
            .iter()
            .any(|row| row["name"].as_str().map(str::trim) == Some(name.as_str()))
            || self.extras.iter().any(|other| other.name == name);
        ensure!(!taken, "a peer named {name} already exists");
        rows.push(json!({"name": name, "url": url, "tokenFile": file, "dispatch": dispatch}));
        write_rows(self.file()?, &rows)?;
        self.saved()
    }

    async fn remove(&self, params: Value) -> Result<Value> {
        known(&params, &["name"])?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| anyhow!("name is required"))?
            .to_owned();
        let _write = self.write.lock().await;
        let mut rows = read_rows(self.file()?)?;
        let before = rows.len();
        rows.retain(|row| row["name"].as_str().map(str::trim) != Some(name.as_str()));
        if rows.len() == before {
            if self.extras.iter().any(|other| other.name == name) {
                bail!("{name} is configured outside peers.json and cannot be removed here");
            }
            bail!("no peer named {name}");
        }
        write_rows(self.file()?, &rows)?;
        self.saved()
    }
}

fn known(params: &Value, keys: &[&str]) -> Result<()> {
    let map = params
        .as_object()
        .ok_or_else(|| anyhow!("expected an object of parameters"))?;
    for key in map.keys() {
        ensure!(keys.contains(&key.as_str()), "unknown field {key:?}");
    }
    Ok(())
}

/// `federation.peerConfig`, `federation.addPeer` and `federation.removePeer`
/// for the peers file `file` (registered without one too, refusing: the
/// methods are part of every hub's vocabulary). `extras` are the peers configured elsewhere,
/// kept across every reload.
pub(crate) fn install(
    registrar: &mut crate::Registrar,
    file: Option<PathBuf>,
    extras: Vec<Peer>,
    reloader: Reloader,
) {
    let editor = Arc::new(Editor {
        file,
        extras,
        reloader,
        write: tokio::sync::Mutex::new(()),
    });
    let read = editor.clone();
    registrar.handler(methods::FEDERATION_PEER_CONFIG, move |caller, _| {
        let editor = read.clone();
        async move {
            require_owner(&caller, "reading the peer configuration")?;
            editor.document()
        }
    });
    let add = editor.clone();
    registrar.handler(methods::FEDERATION_ADD_PEER, move |caller, params| {
        let editor = add.clone();
        async move {
            require_owner(&caller, "adding a federation peer")?;
            editor.add(params).await
        }
    });
    registrar.handler(methods::FEDERATION_REMOVE_PEER, move |caller, params| {
        let editor = editor.clone();
        async move {
            require_owner(&caller, "removing a federation peer")?;
            editor.remove(params).await
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_accept_bus_and_shared_addresses_and_refuse_credentials() {
        assert_eq!(
            normalize_url("ws://box:7000/bus").unwrap(),
            "ws://box:7000/bus"
        );
        assert_eq!(
            normalize_url(" https://box.tailnet.ts.net ").unwrap(),
            "wss://box.tailnet.ts.net/bus"
        );
        assert_eq!(
            normalize_url("http://10.0.0.2:7000/hub/bus").unwrap(),
            "ws://10.0.0.2:7000/hub/bus"
        );
        for (bare, bus) in [
            ("ws://box:7895", "ws://box:7895/bus"),
            ("ws://box:7895/", "ws://box:7895/bus"),
            ("wss://box.tailnet.ts.net", "wss://box.tailnet.ts.net/bus"),
            ("wss://box/hub", "wss://box/hub"),
        ] {
            assert_eq!(normalize_url(bare).unwrap(), bus);
        }
        for refused in [
            "",
            "ftp://box/bus",
            "file:///etc/passwd",
            "box:7000",
            "ws://user:secret@box/bus",
            "wss://box/bus?token=secret",
            "wss://box/bus#x",
            "javascript:alert(1)",
        ] {
            assert!(normalize_url(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn token_files_must_sit_in_the_config_directory_and_hold_one_token() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(config.join("box.token"), "secret-token\n").unwrap();
        std::fs::write(root.path().join("outside.token"), "secret-token").unwrap();
        std::fs::write(config.join("store.json"), "{\n \"token\": \"x\"\n}").unwrap();
        std::fs::write(config.join("empty.token"), "  \n").unwrap();
        // This hub's own secrets and stores are never a peer's token, even
        // when they hold one visible line, or are reached through a link.
        for own in [
            "remote-token",
            "Remote-Token",
            "hub.token",
            "Peers.JSON",
            "peers.json",
            "tokens.json",
            "pairing-codes.json",
            "hub-trusted-hosts",
            ".remote-token.lock",
            "state.db",
        ] {
            std::fs::write(config.join(own), "secret-token").unwrap();
        }
        // A link to one of them is refused too. Windows needs a privilege to
        // make one, so the link case runs on Unix only.
        #[cfg(unix)]
        std::os::unix::fs::symlink(config.join("remote-token"), config.join("linked.token"))
            .unwrap();
        assert_eq!(
            read_token_file(&config, "box.token").unwrap(),
            "secret-token"
        );
        let absolute = config.join("box.token");
        assert_eq!(
            read_token_file(&config, absolute.to_str().unwrap()).unwrap(),
            "secret-token"
        );
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut refused = vec![
            "../outside.token".to_owned(),
            root.path().join("outside.token").display().to_string(),
            "missing.token".into(),
            ".".into(),
            "store.json".into(),
            "empty.token".into(),
            "remote-token".into(),
            "Remote-Token".into(),
            "hub.token".into(),
            "Peers.JSON".into(),
            "peers.json".into(),
            "tokens.json".into(),
            "pairing-codes.json".into(),
            "hub-trusted-hosts".into(),
            ".remote-token.lock".into(),
            "state.db".into(),
        ];
        #[cfg(unix)]
        refused.push("linked.token".into());
        for refused in refused {
            let error = read_token_file(&config, &refused).unwrap_err().to_string();
            assert!(!error.contains("secret-token"), "{error}");
        }
        assert!(
            read_token_file(&config, "../outside.token")
                .unwrap_err()
                .to_string()
                .contains("inside the config directory")
        );
        assert!(
            read_token_file(&config, "remote-token")
                .unwrap_err()
                .to_string()
                .contains("this hub's own files")
        );
    }

    #[test]
    fn rows_round_trip_privately_and_keep_unknown_keys() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("peers.json");
        assert!(read_rows(&file).unwrap().is_empty());
        std::fs::write(&file, "null").unwrap();
        assert!(read_rows(&file).unwrap().is_empty());
        let rows = vec![json!({"name":"box","url":"ws://box/bus","token":"t","note":"kept"})];
        write_rows(&file, &rows).unwrap();
        assert_eq!(read_rows(&file).unwrap(), rows);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&file, "[1]").unwrap();
        assert!(read_rows(&file).is_err());
    }

    /// A hub started without a peers file still answers the editor's
    /// methods (they are in every hub's vocabulary), refusing to edit.
    #[tokio::test]
    async fn a_hub_without_a_peers_file_refuses_to_edit_peers() {
        use crate::{Hub, Options, client::Client};
        let hub = Hub::start(Options::default()).unwrap();
        hub.ready().await.unwrap();
        let owner = Client::connect(&hub.handle()).await.unwrap();
        for (method, params) in [
            ("federation.peerConfig", json!({})),
            (
                "federation.addPeer",
                json!({"name":"worker","url":"ws://box/bus","tokenFile":"worker.token"}),
            ),
            ("federation.removePeer", json!({"name":"worker"})),
        ] {
            let error = owner.call(method, params).await.unwrap_err().to_string();
            assert!(error.contains("without a peers file"), "{method}: {error}");
        }
    }

    /// The editor end to end: only the owner's own connection may use it
    /// (never a scoped operator, nor a peer hub's link calling in); a saved
    /// peer links without a restart; the file is private and holds no token.
    #[tokio::test]
    async fn owner_adds_and_removes_peers_live_and_nobody_else_can() {
        use crate::{
            Hub, Options,
            auth::{self, Scope},
            client::Client,
        };
        use std::time::Duration;
        async fn until(client: &Client, what: impl Fn(&Value) -> bool) -> Value {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let peers = client.call("federation.peers", json!({})).await.unwrap();
                    if what(&peers) {
                        return peers;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("federation.peers never reached the expected state")
        }
        // The other machine: its own peers file, so it serves the editor too.
        let remote_dir = tempfile::tempdir().unwrap();
        let mut options =
            Options::default().handler("config.get", |_, _| async { Ok(json!({"ready":true})) });
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        options.token = "peer-owner-credential".into();
        options.peers_file = Some(remote_dir.path().join("peers.json"));
        let remote = Hub::start(options).unwrap();
        let address = remote.ready().await.unwrap().unwrap();

        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(config.join("worker.token"), "peer-owner-credential\n").unwrap();
        std::fs::write(root.path().join("outside.token"), "peer-owner-credential").unwrap();
        let file = config.join("peers.json");
        let tokens = config.join("tokens.json");
        let operator = auth::mint(&tokens, Scope::Operator, "scoped-operator").unwrap();
        let mut options = Options::default();
        options.scoped_tokens = Some(tokens);
        options.peers_file = Some(file.clone());
        // Configured outside the file: listed, never removable here.
        options.federation_peers = vec![Peer {
            name: "paired".into(),
            url: "ws://127.0.0.1:1/bus".into(),
            token: "unused".into(),
            dispatch: false,
        }];
        let local = Hub::start(options).unwrap();
        local.ready().await.unwrap();
        let owner = Client::connect(&local.handle()).await.unwrap();
        let scoped = Client::from_connection(
            local
                .handle()
                .connect_authenticated(operator.token, false)
                .await
                .unwrap(),
        );
        let add =
            json!({"name":"worker","url":format!("http://{address}"),"tokenFile":"worker.token"});

        // A scoped operator holds a broad tier but is not the owner.
        for (method, params) in [
            ("federation.peerConfig", json!({})),
            ("federation.addPeer", add.clone()),
            ("federation.removePeer", json!({"name":"paired"})),
        ] {
            let error = scoped.call(method, params).await.unwrap_err().to_string();
            assert!(
                error.contains("requires the server owner"),
                "{method}: {error}"
            );
        }
        assert!(!file.exists(), "a refused write left a peers file");

        // Refusals that never write: bad scheme, a token file outside the
        // config directory, a name already taken.
        for (params, expected) in [
            (
                json!({"name":"worker","url":"ftp://box/bus","tokenFile":"worker.token"}),
                "must start with",
            ),
            (
                json!({"name":"worker","url":"ws://box/bus","tokenFile":"../outside.token"}),
                "inside the config directory",
            ),
            (
                json!({"name":"paired","url":"ws://box/bus","tokenFile":"worker.token"}),
                "already exists",
            ),
            (
                json!({"name":"worker","url":"ws://box/bus","token":"inline"}),
                "unknown field",
            ),
        ] {
            let error = owner
                .call("federation.addPeer", params)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("peer-owner-credential"), "{error}");
        }
        assert!(!file.exists());

        let saved = owner.call("federation.addPeer", add).await.unwrap();
        assert_eq!(saved["applied"], true, "{saved}");
        assert_eq!(saved["peers"][0]["name"], "worker");
        assert_eq!(saved["peers"][0]["url"], format!("ws://{address}/bus"));
        assert_eq!(saved["peers"][0]["tokenFile"], "worker.token");
        assert_eq!(saved["others"], json!(["paired"]));
        assert!(!saved.to_string().contains("peer-owner-credential"));
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(!written.contains("peer-owner-credential"), "{written}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // Applied without a restart: the link comes up and forwards calls.
        until(&owner, |peers| {
            peers
                .as_array()
                .unwrap()
                .iter()
                .any(|peer| peer["name"] == "worker" && peer["connected"] == true)
        })
        .await;
        assert_eq!(
            owner
                .call("hub:worker/config.get", json!({}))
                .await
                .unwrap()["ready"],
            true
        );
        let document = owner
            .call("federation.peerConfig", json!({}))
            .await
            .unwrap();
        assert_eq!(document["peers"][0]["connected"], true, "{document}");

        // The link this hub opened is a peer caller on the other machine: it
        // may not add peers there.
        let remote_file = remote_dir.path().join("peers.json");
        std::fs::write(remote_dir.path().join("x.token"), "x").unwrap();
        let error = owner
            .call(
                "hub:worker/federation.addPeer",
                json!({"name":"back","url":"ws://127.0.0.1:1/bus","tokenFile":"x.token"}),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("requires the server owner"), "{error}");
        assert!(!remote_file.exists());

        assert!(
            owner
                .call("federation.removePeer", json!({"name":"paired"}))
                .await
                .unwrap_err()
                .to_string()
                .contains("outside peers.json")
        );
        let removed = owner
            .call("federation.removePeer", json!({"name":"worker"}))
            .await
            .unwrap();
        assert_eq!(removed["applied"], true);
        assert_eq!(removed["peers"], json!([]));
        until(&owner, |peers| {
            peers
                .as_array()
                .unwrap()
                .iter()
                .all(|peer| peer["name"] != "worker")
        })
        .await;
        assert!(
            owner
                .call("hub:worker/config.get", json!({}))
                .await
                .unwrap_err()
                .to_string()
                .contains("unknown federation peer")
        );
        owner.close();
        scoped.close();
        local.shutdown().unwrap();
        remote.shutdown().unwrap();
    }
}
