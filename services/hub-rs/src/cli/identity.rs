use super::{CommandLine, TokenCommand, print_json};
use crate::auth::{self, Scope};
use anyhow::{Result, bail};
use serde_json::json;
use std::{
    io::Write,
    path::{Path, PathBuf},
};
pub(super) fn home_directory() -> Result<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
        .ok_or_else(|| {
            anyhow::anyhow!("home directory unavailable; pass --home-dir and --config-dir")
        })
}
pub fn config_directory() -> Result<PathBuf> {
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(root).join("workspacer"));
    }
    #[cfg(not(windows))]
    if let Some(root) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(root).join("workspacer"));
    }
    let home = home_directory()?;
    Ok(home.join(if cfg!(windows) {
        "AppData/Roaming/workspacer"
    } else {
        ".config/workspacer"
    }))
}
/// What a missing identity is judged against, beside its own lock.
const IDENTITY_LOCK: &str = ".remote-token.lock";
/// The configuration a person (or an installer, or an Electron 0.170.0
/// sharing the folder) may write into a desktop data folder before its
/// first start. See [`load_or_create_desktop_host_token_after`].
const DESKTOP_SEEDED: &[&str] = &["config.yaml", "config.yaml.lock"];

pub fn load_or_create_host_token(directory: &Path, allow_new: bool) -> Result<String> {
    load_or_create_host_token_after(
        directory,
        allow_new,
        &crate::state_loss::Snapshot::take(directory),
    )
}
/// As [`load_or_create_host_token`], judging a missing token against what the
/// directory held before this process wrote into it (`before`), not against
/// files this same start has written since.
///
/// A `config.yaml` counts as existing state here: a server deployment's
/// bootstrap seeds it on every boot, so it cannot tell a fresh volume from a
/// wiped one, and the first identity there is provisioned explicitly.
pub fn load_or_create_host_token_after(
    directory: &Path,
    allow_new: bool,
    before: &crate::state_loss::Snapshot,
) -> Result<String> {
    host_token(directory, allow_new, before, &[IDENTITY_LOCK], SERVE_WAYS)
}
/// The ways forward a refused identity names, as the process that refused
/// can take them: `serve` and `token init-host` take flags, the desktop
/// app's embedded backend only its environment.
const SERVE_WAYS: &str = "Restore remote-token from a backup and start again, supply --token, or start over with a new identity (everything paired must pair again) with --allow-new-token or WORKSPACER_ALLOW_NEW_TOKEN=1";
const DESKTOP_WAYS: &str = "Restore remote-token from a backup and start again, or start over with a new identity (everything paired must pair again) by starting the app with WORKSPACER_ALLOW_NEW_TOKEN=1";
/// [`load_or_create_host_token_after`] for the desktop app's own data
/// folder, where nothing re-seeds a configuration: a `config.yaml` written
/// before the first start (by hand, an installer, a test harness) is no
/// evidence that an identity ever existed, so that start mints one. Every
/// start that had an identity also left files this still counts
/// (`hub-port`, `tokens.json`, `vapid.json`, ...), so a folder restored
/// without its token still refuses.
pub fn load_or_create_desktop_host_token_after(
    directory: &Path,
    allow_new: bool,
    before: &crate::state_loss::Snapshot,
) -> Result<String> {
    let mut neutral = vec![IDENTITY_LOCK];
    neutral.extend_from_slice(DESKTOP_SEEDED);
    host_token(directory, allow_new, before, &neutral, DESKTOP_WAYS)
}
fn host_token(
    directory: &Path,
    allow_new: bool,
    before: &crate::state_loss::Snapshot,
    neutral: &[&str],
    ways: &str,
) -> Result<String> {
    std::fs::create_dir_all(directory)?;
    let _lock = auth::StoreLock::take(&directory.join(".remote-token"))?;
    let path = directory.join("remote-token");
    match std::fs::read_to_string(&path) {
        Ok(token) if !token.trim().is_empty() => return Ok(token.trim().into()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Preserve the CLI's read-error refusal; the diagnostic helper itself
    // follows legacy Suspected's missing/unreadable-root -> false contract.
    std::fs::read_dir(directory)?;
    let evidence = crate::state_loss::evidence_before(
        Some(before),
        directory,
        std::ffi::OsStr::new("remote-token"),
        &neutral.iter().map(std::ffi::OsStr::new).collect::<Vec<_>>(),
    );
    if !evidence.is_empty() && !allow_new {
        // Only what a person may have written before a first start.
        let first = if evidence
            .iter()
            .all(|name| name == "config.yaml" || name == "config.yaml.lock")
        {
            " If this is its first start and you wrote config.yaml yourself, nothing is lost: start once with a new identity."
        } else {
            ""
        };
        bail!(
            "STATE LOSS: remote-token is missing but this configuration directory contains existing state ({} holds {}). Phones, browsers and linked hubs paired with the old identity can no longer connect. {ways}.{first}",
            directory.display(),
            crate::state_loss::describe(&evidence),
        )
    }
    if !evidence.is_empty() {
        eprintln!(
            "STATE LOSS: remote-token was missing beside existing state in {}; minting a new identity as explicitly allowed. Everything paired with the old one must pair again.",
            directory.display()
        );
    }
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::rngs::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow::anyhow!("credential random source unavailable"))?;
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    writeln!(file, "{token}")?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(token)
}
/// Whether a command may make a new identity where one was lost: its own
/// `--allow-new-token`, else the environment.
pub(super) fn allow_new_token(flag: Option<bool>) -> bool {
    flag.unwrap_or_else(|| std::env::var("WORKSPACER_ALLOW_NEW_TOKEN").is_ok_and(|v| v == "1"))
}
/// The binding to this hub's link named `name`: the fingerprint of the
/// credential that link presents, so a renamed link still matches and a
/// different machine later given the same name does not.
fn peer_link(
    directory: &Path,
    peers_file: Option<std::path::PathBuf>,
    name: &str,
) -> Result<auth::PeerLink> {
    let name = name.trim();
    let file = match peers_file {
        Some(file) => file,
        None => directory.join("peers.json"),
    };
    let peers = crate::federation::load_peers(&file)?;
    let peer = peers.iter().find(|peer| peer.name == name).ok_or_else(|| {
        anyhow::anyhow!(
            "no linked hub named {name} in {} (bind a credential to one of this hub's own links)",
            file.display()
        )
    })?;
    if peer.token.trim().is_empty() {
        anyhow::bail!("the link {name} has no credential to match");
    }
    Ok(auth::PeerLink {
        name: name.to_owned(),
        credential: auth::fingerprint(&peer.token),
    })
}

pub(super) fn token(
    args: &CommandLine,
    directory: &Path,
    command: &TokenCommand,
    out: &mut dyn Write,
) -> Result<i32> {
    let path = args.tokens_path_in(directory);
    match command {
        TokenCommand::InitHost { allow_new_token } => {
            let token = load_or_create_host_token(directory, *allow_new_token)?;
            print_json(
                out,
                &json!({"path":directory.join("remote-token"),"prefix":token.chars().take(8).collect::<String>()}),
            )?;
        }
        TokenCommand::Create {
            scope,
            label,
            peer,
            peers_file,
            drives_full_access,
            browsers,
            ..
        } => {
            let scope = Scope::parse(scope)?;
            // Resolved first: a link that does not exist mints nothing, and
            // the binding is written with the credential, in one change.
            let link = peer
                .as_deref()
                .map(|peer| peer_link(directory, peers_file.clone(), peer))
                .transpose()?;
            let record =
                auth::mint_bound(&path, scope, label, link, *drives_full_access, *browsers)?;
            if args.json {
                print_json(out, &serde_json::to_value(record)?)?
            } else {
                writeln!(out, "{}", record.token)?
            }
        }
        TokenCommand::Browsers { reference, off } => {
            let record = auth::let_show_browsers(&path, reference, !off)?;
            let id: String = record.id().chars().take(12).collect();
            writeln!(
                out,
                "{id} {} show and use the browsers of this machine's agents",
                if *off { "may no longer" } else { "may now" }
            )?
        }
        TokenCommand::BindPeer {
            reference,
            peer,
            peers_file,
        } => {
            let link = peer
                .as_deref()
                .filter(|peer| !peer.trim().is_empty())
                .map(|peer| peer_link(directory, peers_file.clone(), peer))
                .transpose()?;
            let record = auth::bind_peer(&path, reference, link.clone())?;
            let id: String = record.id().chars().take(12).collect();
            match &link {
                Some(link) => writeln!(
                    out,
                    "{id} is held by the hub this hub links to as {}",
                    link.name
                )?,
                None => writeln!(out, "{id} is no longer bound to a linked hub")?,
            }
        }
        TokenCommand::List => {
            let now = chrono::Utc::now();
            // A paired-device session stores only a hash, so its id (a
            // prefix of that hash) is what `token revoke` takes for it.
            // A binding names the link by the credential it presents, so the
            // link's current name is shown (a link renamed since still
            // matches; one gone or re-pointed shows as such).
            let links = args
                .directory()
                .ok()
                .and_then(|dir| crate::federation::load_peers(&dir.join("peers.json")).ok())
                .unwrap_or_default();
            let peer_now = |link: &auth::PeerLink| {
                links
                    .iter()
                    .find(|peer| {
                        !peer.token.is_empty()
                            && auth::credential_eq(
                                &auth::fingerprint(&peer.token),
                                &link.credential,
                            )
                    })
                    .map(|peer| peer.name.clone())
            };
            let rows:Vec<_>=auth::load(&path)?.into_iter().filter(|record|!record.expired(now)).map(|record|{let link=record.peer_link();json!({"prefix":record.token.chars().take(8).collect::<String>(),"id":record.id().chars().take(12).collect::<String>(),"scope":record.scope,"label":record.label,"created":record.created,"expires":record.expires,"session":record.is_session(),"facadeAuthority":record.facade_authority,"browsers":record.shows_browsers(),"peer":link.as_ref().map(|link|link.name.clone()),"peerNow":link.as_ref().and_then(&peer_now)})}).collect();
            if args.json {
                print_json(out, &json!(rows))?
            } else {
                for row in rows {
                    let reference = match row["prefix"].as_str().unwrap() {
                        "" => row["id"].as_str().unwrap(),
                        prefix => prefix,
                    };
                    let expires = match row["expires"].as_str().unwrap() {
                        "" => String::new(),
                        at => format!("  expires {at}"),
                    };
                    let peer = match (row["peer"].as_str(), row["peerNow"].as_str()) {
                        (None, _) => String::new(),
                        (Some(_), Some(now)) => format!("  peer {now}"),
                        (Some(bound), None) => {
                            format!("  peer {bound} (no link presents the bound credential now)")
                        }
                    };
                    let browsers = match row["browsers"].as_bool() {
                        Some(true) => "  browsers",
                        _ => "",
                    };
                    writeln!(
                        out,
                        "{}  {}  {}{}{}{}",
                        reference,
                        row["scope"].as_str().unwrap(),
                        row["label"].as_str().unwrap(),
                        expires,
                        peer,
                        browsers
                    )?
                }
            }
        }
        TokenCommand::Pair {
            scope,
            drives_full_access,
            url,
        } => {
            let scope = Scope::parse(scope)?;
            let (code, expires) = crate::pairing::mint(
                &path,
                crate::pairing::Grant {
                    scope,
                    drives_full_access: *drives_full_access,
                },
            )?;
            // The code rides in the fragment: never sent to a server, proxy
            // or access log, and the page strips it once it has paired.
            let link = url
                .as_deref()
                .map(|base| format!("{}/m-next/#pair={code}", base.trim_end_matches('/')));
            if args.json {
                print_json(
                    out,
                    &json!({"code":code,"scope":scope.name(),"expires":expires,"link":link}),
                )?
            } else {
                writeln!(out, "{}", link.as_deref().unwrap_or(&code))?;
                writeln!(
                    out,
                    "single use, {} access, expires {expires}",
                    scope.name()
                )?;
            }
        }
        TokenCommand::Revoke { reference } => {
            let record = auth::revoke(&path, reference)?;
            print_json(
                out,
                &json!({"revoked":true,"scope":record.scope,"label":record.label}),
            )?
        }
        TokenCommand::FacadeAuthority { label, enabled } => {
            auth::update_records(&path, |records| {
                let indices: Vec<_> = records
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.label == *label)
                    .map(|(i, _)| i)
                    .collect();
                if label.is_empty() || indices.len() != 1 {
                    bail!("service label must identify exactly one token")
                };
                let record = &mut records[indices[0]];
                if record.scope() != Some(Scope::Operator) || !record.is_dedicated() {
                    bail!(
                        "facade authority requires a dedicated operator service token, not a session or pairing"
                    )
                };
                record.facade_authority = *enabled;
                Ok(())
            })?;
            print_json(out, &json!({"label":label,"facadeAuthority":enabled}))?
        }
    }
    Ok(0)
}
