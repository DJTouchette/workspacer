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
pub fn load_or_create_host_token_after(
    directory: &Path,
    allow_new: bool,
    before: &crate::state_loss::Snapshot,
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
    let previous = crate::state_loss::suspected_before(
        Some(before),
        directory,
        std::ffi::OsStr::new("remote-token"),
        &[std::ffi::OsStr::new(".remote-token.lock")],
    );
    if previous && !allow_new {
        bail!(
            "STATE LOSS: remote-token is missing but this configuration directory contains existing state; restore the pairing credential, supply --token, or explicitly use --allow-new-token"
        )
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
/// The binding to this hub's link named `name`: the fingerprint of the
/// credential that link presents, so a renamed link still matches and a
/// different machine later given the same name does not.
fn peer_link(
    args: &CommandLine,
    peers_file: Option<std::path::PathBuf>,
    name: &str,
) -> Result<auth::PeerLink> {
    let name = name.trim();
    let file = match peers_file {
        Some(file) => file,
        None => args.directory()?.join("peers.json"),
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
    command: &TokenCommand,
    out: &mut dyn Write,
) -> Result<i32> {
    let path = args.tokens_path()?;
    match command {
        TokenCommand::InitHost { allow_new_token } => {
            let directory = args.directory()?;
            let token = load_or_create_host_token(&directory, *allow_new_token)?;
            print_json(
                out,
                &json!({"path":directory.join("remote-token"),"prefix":token.chars().take(8).collect::<String>()}),
            )?;
        }
        TokenCommand::Create {
            scope, label, peer, ..
        } => {
            let scope = Scope::parse(scope)?;
            // Resolved first: a link that does not exist mints nothing.
            let link = peer
                .as_deref()
                .map(|peer| peer_link(args, None, peer))
                .transpose()?;
            let mut record = auth::mint(&path, scope, label)?;
            if link.is_some() {
                record = auth::bind_peer(&path, &record.id(), link)?;
            }
            if args.json {
                print_json(out, &serde_json::to_value(record)?)?
            } else {
                writeln!(out, "{}", record.token)?
            }
        }
        TokenCommand::BindPeer {
            reference,
            peer,
            peers_file,
        } => {
            let link = peer
                .as_deref()
                .filter(|peer| !peer.trim().is_empty())
                .map(|peer| peer_link(args, peers_file.clone(), peer))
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
            let rows:Vec<_>=auth::load(&path)?.into_iter().filter(|record|!record.expired(now)).map(|record|json!({"prefix":record.token.chars().take(8).collect::<String>(),"id":record.id().chars().take(12).collect::<String>(),"scope":record.scope,"label":record.label,"created":record.created,"expires":record.expires,"session":record.is_session(),"facadeAuthority":record.facade_authority,"peer":record.peer_link().map(|link|link.name)})).collect();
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
                    writeln!(
                        out,
                        "{}  {}  {}{}",
                        reference,
                        row["scope"].as_str().unwrap(),
                        row["label"].as_str().unwrap(),
                        expires
                    )?
                }
            }
        }
        TokenCommand::Pair { scope, url } => {
            let scope = Scope::parse(scope)?;
            let (code, expires) = crate::pairing::mint(&path, scope)?;
            // The code rides in the fragment: never sent to a server, proxy
            // or access log, and the page strips it once it has paired.
            let link = url
                .as_deref()
                .map(|base| format!("{}/m#pair={code}", base.trim_end_matches('/')));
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
                if record.scope() != Some(Scope::Operator)
                    || record.label.starts_with("session:")
                    || record.label.starts_with("Remote Control: ")
                    || record
                        .metadata
                        .get("role")
                        .is_some_and(|role| !role.is_null() && role != "")
                {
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
