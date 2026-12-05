//! Turning a verified download into `.<name>.staged` beside the install.
//!
//! The download is opened once, without following a symbolic link, hashed
//! again on that handle, and unpacked or copied from the same handle, so the
//! bytes that were checked are the bytes that are staged.
//!
//! - Linux archive: only `<top>/lib/workspacer-native/` is taken, plus the
//!   top-level `uninstall.sh`. Plain files and folders only; links, devices,
//!   FIFOs, sparse files, `..`, absolute paths and duplicates refuse the
//!   whole archive, as do more than 10,000 entries or 2 GiB. Permissions are
//!   not preserved beyond the read/write/execute bits, less group and other
//!   write. The install's `installed-files` record and `uninstall.sh` are
//!   carried into the staged folder so `wks-native-uninstall` keeps working.
//! - AppImage: must be an ELF file carrying the type 2 AppImage magic.
//! - macOS: the `.dmg` is attached read-only, `Workspacer.app` must pass
//!   `codesign --verify --deep --strict` (and come from the same Developer
//!   ID team when this app has one), and is copied out with `ditto`. The
//!   image is always detached.
use anyhow::{Context, Result, bail, ensure};
use sha2::Digest;
use std::io::{Read, Seek, Write};
use std::path::{Component, Path, PathBuf};

use super::kind::InstallKind;
use super::swap;

pub const MAX_ENTRIES: usize = 10_000;
pub const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_UNINSTALLER: u64 = 1024 * 1024;
const RECORD: &str = "installed-files";
const UNINSTALLER: &str = "uninstall.sh";

/// Open a download without following a link, as a regular file.
pub fn open_download(path: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("Could not open the download {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "The download is not a regular file"
    );
    Ok(file)
}

/// SHA-256 of everything in `file`, read from its start.
pub fn sha256_of(file: &mut std::fs::File) -> Result<String> {
    file.rewind()?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    file.rewind()?;
    Ok(hex(&hasher.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Re-hash on the handle and compare.
fn verify(file: &mut std::fs::File, sha256: &str) -> Result<()> {
    let actual = sha256_of(file)?;
    ensure!(
        actual.eq_ignore_ascii_case(sha256),
        "The download's checksum no longer matches"
    );
    Ok(())
}

/// Stage `download` (already checked against `sha256`) for `kind`'s install.
/// `name` is the release asset's file name; `version` the release version.
/// Refused while a swap journal in `state_dir` is unsettled.
pub fn stage(
    state_dir: &Path,
    kind: &InstallKind,
    download: &Path,
    sha256: &str,
    version: &str,
    name: &str,
) -> Result<PathBuf> {
    let target = kind
        .target()
        .context("This install cannot update itself")?
        .to_path_buf();
    swap::ensure_no_journal(state_dir)?;
    let mut file = open_download(download)?;
    verify(&mut file, sha256)?;
    let staged = swap::staged_path(&target);
    swap::clear(&staged, &target)?;
    let result = match kind {
        InstallKind::Archive { .. } => {
            let top = name
                .strip_suffix(".tar.gz")
                .context("The Linux update is not a .tar.gz")?;
            stage_archive(file, &target, &staged, top, version)
        }
        InstallKind::AppImage { .. } => stage_appimage(file, &staged),
        InstallKind::MacApp { .. } => stage_dmg(file, download, sha256, &target, &staged, version),
        _ => bail!("This install cannot update itself"),
    };
    if result.is_err() {
        let _ = swap::clear(&staged, &target);
    }
    result.map(|()| staged)
}

/// Unpack `top/lib/workspacer-native/` from a release archive into `staged`.
pub fn stage_archive(
    file: std::fs::File,
    target: &Path,
    staged: &Path,
    top: &str,
    version: &str,
) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o755)
        .create(staged)
        .with_context(|| format!("Could not create {}", staged.display()))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    archive.set_preserve_permissions(false);
    archive.set_mask(0o022);
    archive.set_overwrite(false);
    archive.set_unpack_xattrs(false);
    archive.set_preserve_ownerships(false);
    let mut seen = std::collections::HashSet::new();
    let (mut entries, mut bytes) = (0usize, 0u64);
    let mut uninstaller: Option<Vec<u8>> = None;
    for entry in archive
        .entries()
        .context("The update archive is unreadable")?
    {
        let mut entry = entry.context("The update archive is unreadable")?;
        entries += 1;
        ensure!(
            entries <= MAX_ENTRIES,
            "The update archive has more than {MAX_ENTRIES} entries"
        );
        // `entry.size()`, not the header's field: a PAX `size` record
        // overrides the header, and it is what the reader will consume.
        let size = entry.size();
        bytes = bytes.saturating_add(size);
        ensure!(
            bytes <= MAX_BYTES,
            "The update archive is larger than 2 GiB"
        );
        let kind = entry.header().entry_type();
        let is_dir = kind == tar::EntryType::Directory;
        ensure!(
            is_dir || kind == tar::EntryType::Regular,
            "The update archive holds something other than files and folders ({kind:?})"
        );
        let path = entry.path()?.into_owned();
        let mut parts = Vec::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => parts.push(
                    part.to_str()
                        .context("The update archive has a name that is not UTF-8")?
                        .to_owned(),
                ),
                Component::CurDir => {}
                _ => bail!("The update archive has an unsafe path: {}", path.display()),
            }
        }
        ensure!(
            seen.insert(parts.clone()),
            "The update archive lists {} twice",
            path.display()
        );
        let Some((first, rest)) = parts.split_first() else {
            continue;
        };
        ensure!(
            first == top,
            "The update archive is not {top} (found {first})"
        );
        match rest {
            [file] if file == UNINSTALLER && !is_dir => {
                ensure!(size <= MAX_UNINSTALLER, "uninstall.sh is too large");
                let mut bytes = Vec::new();
                (&mut entry).take(MAX_UNINSTALLER).read_to_end(&mut bytes)?;
                uninstaller = Some(bytes);
            }
            [lib, native, inner @ ..] if lib == "lib" && native == "workspacer-native" => {
                if inner.is_empty() {
                    ensure!(is_dir, "lib/workspacer-native is not a folder");
                    continue;
                }
                let destination = inner
                    .iter()
                    .fold(staged.to_path_buf(), |p, part| p.join(part));
                if let Some(parent) = destination.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                entry
                    .unpack(&destination)
                    .with_context(|| format!("Could not unpack {}", path.display()))?;
            }
            _ => {}
        }
    }
    normalise(staged)?;
    let executable = staged.join("wks-native");
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::symlink_metadata(&executable)
            .context("The update archive has no lib/workspacer-native/wks-native")?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o100 != 0,
            "The update's wks-native is not an executable file"
        );
    }
    let stamped = super::kind::stamped_version(staged);
    ensure!(
        stamped.as_deref() == Some(version),
        "The update archive is version {}, not {version}",
        stamped.as_deref().unwrap_or("unknown")
    );
    carry_over(target, staged, uninstaller)?;
    sync_tree(staged)?;
    Ok(())
}

/// Folders 0755; files keep their execute bits, owner read/write added.
fn normalise(root: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = std::fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                let mode = meta.permissions().mode() & 0o755 | 0o600;
                std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(mode))?;
            } else {
                bail!("{} is not a plain file", entry.path().display());
            }
        }
    }
    Ok(())
}

/// The install's record of what `install.sh` wrote, extended with any file
/// the new version adds, and `uninstall.sh` (the archive's, else the one
/// installed), so `<prefix>/bin/wks-native-uninstall` still finds it.
fn carry_over(target: &Path, staged: &Path, uninstaller: Option<Vec<u8>>) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let script = match uninstaller {
        Some(bytes) => Some(bytes),
        None => std::fs::read(target.join(UNINSTALLER)).ok(),
    };
    if let Some(script) = script {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(staged.join(UNINSTALLER))
            .context("Could not stage uninstall.sh")?;
        file.write_all(&script)?;
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    }
    let Ok(record) = std::fs::read_to_string(target.join(RECORD)) else {
        return Ok(());
    };
    // The record names files by the folder install.sh was given, which may
    // not be the canonical path.
    let lib = record
        .lines()
        .find_map(|line| line.strip_suffix("/wks-native"))
        .map(str::to_owned)
        .unwrap_or_else(|| target.display().to_string());
    let mut lines: Vec<String> = record.lines().map(str::to_owned).collect();
    let mut names: Vec<String> = std::fs::read_dir(staged)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name != RECORD)
        .collect();
    names.sort();
    for name in names {
        let line = format!("{lib}/{name}");
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(staged.join(RECORD))
        .context("Could not stage the install record")?
        .write_all(text.as_bytes())?;
    Ok(())
}

/// fsync every file and folder under `root`.
fn sync_tree(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else {
                std::fs::File::open(entry.path())?.sync_all()?;
            }
        }
        swap::sync_dir(&dir)?;
    }
    Ok(())
}

/// An ELF executable carrying the type 2 AppImage magic (`AI\x02` at 8).
pub fn is_appimage(header: &[u8]) -> bool {
    header.len() >= 11 && header.starts_with(b"\x7fELF") && &header[8..11] == b"AI\x02"
}

pub fn stage_appimage(mut file: std::fs::File, staged: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut header = [0u8; 16];
    file.rewind()?;
    file.read_exact(&mut header)
        .context("The update is too short to be an AppImage")?;
    ensure!(is_appimage(&header), "The update is not an AppImage");
    file.rewind()?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(staged)
        .with_context(|| format!("Could not create {}", staged.display()))?;
    std::io::copy(&mut file, &mut out)?;
    use std::os::unix::fs::PermissionsExt;
    out.set_permissions(std::fs::Permissions::from_mode(0o755))?;
    out.sync_all()?;
    swap::sync_dir(staged.parent().unwrap_or(Path::new(".")))?;
    Ok(())
}

/// The Developer ID team of this app's signature, when it has one.
/// `codesign -dv` prints `TeamIdentifier=…` and `Authority=…` on stderr.
pub fn developer_team(details: &str) -> Option<String> {
    let developer_id = details
        .lines()
        .any(|line| line.starts_with("Authority=Developer ID Application"));
    let team = details
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))?
        .trim();
    (developer_id && valid_team(team)).then(|| team.to_owned())
}

/// A Team ID is exactly ten ASCII letters and digits.
pub fn valid_team(team: &str) -> bool {
    team.len() == 10 && team.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The designated requirement a same-team update must meet.
pub fn team_requirement(team: &str) -> Result<String> {
    ensure!(valid_team(team), "The app's Team ID is not valid");
    Ok(format!(
        "-R=anchor apple generic and certificate leaf[subject.OU] = \"{team}\""
    ))
}

#[cfg(target_os = "macos")]
fn stage_dmg(
    mut file: std::fs::File,
    download: &Path,
    sha256: &str,
    target: &Path,
    staged: &Path,
    version: &str,
) -> Result<()> {
    use std::process::Command;
    struct Mounted(PathBuf);
    impl Drop for Mounted {
        fn drop(&mut self) {
            let _ = Command::new("/usr/bin/hdiutil")
                .args(["detach", "-force"])
                .arg(&self.0)
                .output();
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    let run = |command: &mut Command, what: &str| -> Result<String> {
        let output = command
            .output()
            .with_context(|| format!("Could not run {what}"))?;
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        ensure!(output.status.success(), "{what} failed: {}", text.trim());
        Ok(text)
    };
    let details = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=2"])
        .arg(target)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap_or_default();
    let requirement = developer_team(&details)
        .map(|team| team_requirement(&team))
        .transpose()?;
    // The bytes hdiutil reads are the ones just hashed on this handle.
    verify(&mut file, sha256)?;
    let mount = download
        .parent()
        .context("The download has no folder")?
        .join("mount");
    std::fs::create_dir(&mount)?;
    let mounted = Mounted(mount.clone());
    run(
        Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(download),
        "hdiutil attach",
    )?;
    let app = mount.join("Workspacer.app");
    ensure!(
        std::fs::symlink_metadata(&app).is_ok_and(|m| m.is_dir()),
        "The disk image has no Workspacer.app"
    );
    let check = |path: &Path| -> Result<()> {
        let mut command = Command::new("/usr/bin/codesign");
        command.args(["--verify", "--deep", "--strict"]);
        if let Some(requirement) = &requirement {
            command.arg(requirement);
        }
        run(command.arg(path), "codesign --verify").map(|_| ())
    };
    check(&app)?;
    run(
        Command::new("/usr/bin/ditto").arg(&app).arg(staged),
        "ditto",
    )?;
    drop(mounted);
    check(staged)?;
    let stamped = super::kind::stamped_version(staged);
    ensure!(
        stamped.as_deref() == Some(version),
        "The update is version {}, not {version}",
        stamped.as_deref().unwrap_or("unknown")
    );
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn stage_dmg(_: std::fs::File, _: &Path, _: &str, _: &Path, _: &Path, _: &str) -> Result<()> {
    bail!("A disk image can only be installed on macOS")
}

#[cfg(test)]
pub(crate) mod tests {
    /// One archive entry: path, type, mode and contents.
    pub(crate) type OwnedEntry = (String, tar::EntryType, u32, Vec<u8>);

    use super::*;

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-stage-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    /// Entries for `tar::Builder`: (path, type, mode, contents).
    pub(crate) type Entry<'a> = (&'a str, tar::EntryType, u32, &'a [u8]);

    pub(crate) fn archive(path: &Path, entries: &[Entry]) {
        let file = std::fs::File::create(path).unwrap();
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        for (name, kind, mode, data) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_mode(*mode);
            header.set_size(if kind.is_file() { data.len() as u64 } else { 0 });
            if kind.is_symlink() || kind.is_hard_link() {
                header.set_link_name("../../etc/passwd").unwrap();
            }
            // set_path refuses "..", so write the raw name.
            let bytes = name.as_bytes();
            header.as_old_mut().name[..bytes.len()].copy_from_slice(bytes);
            header.set_cksum();
            builder.append(&header, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }

    pub(crate) const TOP: &str = "workspacer-2.0.0-linux-x64";

    pub(crate) fn release(version: &str) -> Vec<OwnedEntry> {
        let top = format!("workspacer-{version}-linux-x64");
        vec![
            (format!("{top}/"), tar::EntryType::Directory, 0o755, vec![]),
            (
                format!("{top}/lib/"),
                tar::EntryType::Directory,
                0o755,
                vec![],
            ),
            (
                format!("{top}/lib/workspacer-native/"),
                tar::EntryType::Directory,
                0o755,
                vec![],
            ),
            (
                format!("{top}/lib/workspacer-native/wks-native"),
                tar::EntryType::Regular,
                0o4777,
                b"new binary".to_vec(),
            ),
            (
                format!("{top}/lib/workspacer-native/wks-shim"),
                tar::EntryType::Regular,
                0o775,
                b"shim".to_vec(),
            ),
            (
                format!("{top}/lib/workspacer-native/build-stamp.json"),
                tar::EntryType::Regular,
                0o666,
                format!(r#"{{"version":"{version}"}}"#).into_bytes(),
            ),
            (
                format!("{top}/install.sh"),
                tar::EntryType::Regular,
                0o755,
                b"#!/bin/sh\n".to_vec(),
            ),
            (
                format!("{top}/uninstall.sh"),
                tar::EntryType::Regular,
                0o755,
                b"#!/bin/sh\n# new uninstaller\n".to_vec(),
            ),
            (
                format!("{top}/README.txt"),
                tar::EntryType::Regular,
                0o644,
                b"readme".to_vec(),
            ),
        ]
    }

    pub(crate) fn write_release(path: &Path, entries: &[OwnedEntry]) {
        let borrowed: Vec<Entry> = entries
            .iter()
            .map(|(n, k, m, d)| (n.as_str(), *k, *m, d.as_slice()))
            .collect();
        archive(path, &borrowed);
    }

    /// An installed `lib/workspacer-native` at version 1.0.0 with its record.
    pub(crate) fn installed(prefix: &Path) -> PathBuf {
        let lib = prefix.join("lib/workspacer-native");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("wks-native"), "old binary").unwrap();
        std::fs::write(lib.join("build-stamp.json"), r#"{"version":"1.0.0"}"#).unwrap();
        std::fs::write(lib.join("uninstall.sh"), "#!/bin/sh\n# old uninstaller\n").unwrap();
        std::fs::write(
            lib.join(RECORD),
            format!(
                "{0}/wks-native\n{0}/build-stamp.json\n{0}/uninstall.sh\n{1}/share/doc/workspacer-native/README.txt\n{1}/bin/wks-native-uninstall\n",
                lib.display(),
                prefix.display()
            ),
        )
        .unwrap();
        lib
    }

    fn run(entries: &[OwnedEntry]) -> (PathBuf, PathBuf, Result<()>) {
        let root = scratch("archive");
        let lib = installed(&root.join("prefix"));
        let tarball = root.join(format!("{TOP}.tar.gz"));
        write_release(&tarball, entries);
        let staged = swap::staged_path(&lib);
        let file = open_download(&tarball).unwrap();
        let result = stage_archive(file, &lib, &staged, TOP, "2.0.0");
        (root, staged, result)
    }

    #[test]
    fn a_release_archive_stages_its_lib_with_safe_modes_and_the_uninstaller() {
        use std::os::unix::fs::PermissionsExt;
        let (root, staged, result) = run(&release("2.0.0"));
        result.unwrap();
        let mode = |name: &str| {
            std::fs::metadata(staged.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        assert_eq!(
            std::fs::read(staged.join("wks-native")).unwrap(),
            b"new binary"
        );
        // setuid and group/other write are dropped.
        assert_eq!(mode("wks-native"), 0o755);
        assert_eq!(mode("wks-shim"), 0o755);
        assert_eq!(mode("build-stamp.json"), 0o644);
        assert_eq!(mode("uninstall.sh"), 0o755);
        assert!(
            std::fs::read_to_string(staged.join("uninstall.sh"))
                .unwrap()
                .contains("new uninstaller")
        );
        // Only lib/workspacer-native (and uninstall.sh) is taken.
        assert!(!staged.join("install.sh").exists());
        assert!(!staged.join("README.txt").exists());
        let record = std::fs::read_to_string(staged.join(RECORD)).unwrap();
        let lib = root.join("prefix/lib/workspacer-native");
        assert!(
            record.contains(&format!("{}/wks-shim\n", lib.display())),
            "{record}"
        );
        assert!(record.contains("/bin/wks-native-uninstall\n"), "{record}");
        assert_eq!(
            record
                .matches(&format!("{}/uninstall.sh", lib.display()))
                .count(),
            1
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_installed_uninstaller_is_kept_when_the_archive_has_none() {
        let mut entries = release("2.0.0");
        entries.retain(|(name, ..)| !name.ends_with("/uninstall.sh"));
        let (root, staged, result) = run(&entries);
        result.unwrap();
        assert!(
            std::fs::read_to_string(staged.join("uninstall.sh"))
                .unwrap()
                .contains("old uninstaller")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adversarial_archives_are_refused() {
        let lib_entry = |name: &str, kind, data: &[u8]| {
            (
                format!("{TOP}/lib/workspacer-native/{name}"),
                kind,
                0o755,
                data.to_vec(),
            )
        };
        let cases: Vec<(&str, Vec<OwnedEntry>)> = vec![
            (
                "symlink",
                vec![lib_entry("link", tar::EntryType::Symlink, b"")],
            ),
            (
                "hard link",
                vec![lib_entry("link", tar::EntryType::Link, b"")],
            ),
            ("device", vec![lib_entry("dev", tar::EntryType::Char, b"")]),
            ("block", vec![lib_entry("blk", tar::EntryType::Block, b"")]),
            ("fifo", vec![lib_entry("fifo", tar::EntryType::Fifo, b"")]),
            (
                "sparse",
                vec![lib_entry("sparse", tar::EntryType::GNUSparse, b"")],
            ),
            (
                "dotdot",
                vec![(
                    format!("{TOP}/lib/workspacer-native/../../../escape"),
                    tar::EntryType::Regular,
                    0o644,
                    b"x".to_vec(),
                )],
            ),
            (
                "absolute",
                vec![(
                    "/tmp/escape".into(),
                    tar::EntryType::Regular,
                    0o644,
                    b"x".to_vec(),
                )],
            ),
            (
                "duplicate",
                vec![lib_entry("wks-native", tar::EntryType::Regular, b"again")],
            ),
            (
                "other top",
                vec![(
                    "elsewhere/x".into(),
                    tar::EntryType::Regular,
                    0o644,
                    b"x".to_vec(),
                )],
            ),
        ];
        for (label, extra) in cases {
            let mut entries = release("2.0.0");
            entries.extend(extra);
            let (root, staged, result) = run(&entries);
            assert!(result.is_err(), "{label} was accepted");
            assert!(!root.join("escape").exists() && !Path::new("/tmp/escape").exists());
            let _ = staged;
            std::fs::remove_dir_all(&root).unwrap();
        }
        // A different version than the release says.
        let (root, _, result) = {
            let root = scratch("version");
            let lib = installed(&root.join("prefix"));
            let tarball = root.join(format!("{TOP}.tar.gz"));
            write_release(&tarball, &release("2.0.0"));
            let staged = swap::staged_path(&lib);
            let file = open_download(&tarball).unwrap();
            let result = stage_archive(file, &lib, &staged, TOP, "2.0.1");
            (root, staged, result)
        };
        assert!(format!("{:#}", result.unwrap_err()).contains("not 2.0.1"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn too_many_entries_are_refused() {
        let mut entries = release("2.0.0");
        for n in 0..=MAX_ENTRIES {
            entries.push((
                format!("{TOP}/share/{n}"),
                tar::EntryType::Regular,
                0o644,
                vec![],
            ));
        }
        let (root, _, result) = run(&entries);
        assert!(format!("{:#}", result.unwrap_err()).contains("entries"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_symlinked_download_is_refused() {
        let root = scratch("symlink");
        let real = root.join("real.tar.gz");
        std::fs::write(&real, "x").unwrap();
        let link = root.join("link.tar.gz");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(open_download(&link).is_err());
        assert!(open_download(&real).is_ok());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn staging_rechecks_the_checksum_on_its_own_handle() {
        let root = scratch("checksum");
        let lib = installed(&root.join("prefix"));
        let tarball = root.join(format!("{TOP}.tar.gz"));
        write_release(&tarball, &release("2.0.0"));
        let kind = InstallKind::Archive {
            target: lib.clone(),
        };
        let state = root.join("state");
        let name = format!("{TOP}.tar.gz");
        let wrong = "0".repeat(64);
        let error = stage(&state, &kind, &tarball, &wrong, "2.0.0", &name).unwrap_err();
        assert!(format!("{error:#}").contains("checksum"));
        assert!(!swap::staged_path(&lib).exists());
        let right = sha256_of(&mut std::fs::File::open(&tarball).unwrap()).unwrap();

        // Nothing is staged while an earlier swap is unsettled, and the
        // refusal says which file to remove once the install is checked.
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let journal = swap::Journal::new(
            swap::Op::Update,
            &lib,
            &other,
            &swap::previous_path(&lib),
            false,
        )
        .unwrap();
        swap::write_journal(&state, &journal).unwrap();
        let error = format!(
            "{:#}",
            stage(&state, &kind, &tarball, &right, "2.0.0", &name).unwrap_err()
        );
        assert!(
            error.contains(&swap::journal_path(&state).display().to_string()),
            "{error}"
        );
        assert!(!swap::staged_path(&lib).exists());
        swap::remove_journal(&state).unwrap();

        let staged = stage(&state, &kind, &tarball, &right, "2.0.0", &name).unwrap();
        assert_eq!(staged, swap::staged_path(&lib));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_a_type_2_appimage_is_staged() {
        let root = scratch("appimage");
        let image = root.join("download.AppImage");
        let mut bytes = b"\x7fELF\x02\x01\x01\x00AI\x02\x00\x00\x00\x00\x00".to_vec();
        bytes.extend_from_slice(b"payload");
        std::fs::write(&image, &bytes).unwrap();
        let staged = root.join(".Workspacer.AppImage.staged");
        stage_appimage(open_download(&image).unwrap(), &staged).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), bytes);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&staged).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let elf = root.join("plain");
        std::fs::write(
            &elf,
            b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00",
        )
        .unwrap();
        assert!(stage_appimage(open_download(&elf).unwrap(), &root.join("other")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn team_ids_are_validated_before_they_enter_a_requirement() {
        let details = "Executable=/Applications/Workspacer.app/Contents/MacOS/wks-native\n\
                       Authority=Developer ID Application: Example (AB12CD34EF)\n\
                       Authority=Developer ID Certification Authority\n\
                       TeamIdentifier=AB12CD34EF\n";
        assert_eq!(developer_team(details).as_deref(), Some("AB12CD34EF"));
        assert_eq!(
            team_requirement("AB12CD34EF").unwrap(),
            "-R=anchor apple generic and certificate leaf[subject.OU] = \"AB12CD34EF\""
        );
        // Ad hoc: no Developer ID, so only integrity is checked.
        assert_eq!(
            developer_team("Signature=adhoc\nTeamIdentifier=not set\n"),
            None
        );
        assert!(team_requirement("AB12\" or 1").is_err());
        assert!(!valid_team("AB12CD34E"));
        assert!(!valid_team("AB12CD34EF1"));
        assert!(!valid_team("AB12CD34E-"));
    }
}

#[cfg(test)]
mod raw_archives {
    //! Archives written block by block, for headers `tar::Builder` will not
    //! produce: PAX and GNU extensions, odd type flags, sizes that disagree.
    use super::tests::*;
    use super::*;

    fn raw_header(name: &str, kind: u8, size: u64, mode: u32) -> [u8; 512] {
        let mut h = tar::Header::new_ustar();
        h.set_entry_type(tar::EntryType::new(kind));
        h.set_size(size);
        h.set_mode(mode);
        let b = name.as_bytes();
        h.as_old_mut().name[..b.len()].copy_from_slice(b);
        h.set_cksum();
        *h.as_bytes()
    }

    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        loop {
            let total = len.to_string().len() + body.len();
            if total == len {
                break;
            }
            len = total;
        }
        format!("{len}{body}").into_bytes()
    }

    fn pad(w: &mut dyn std::io::Write, n: u64) {
        let rem = (512 - (n % 512)) % 512;
        w.write_all(&vec![0u8; rem as usize]).unwrap();
    }

    fn pax(w: &mut dyn std::io::Write, key: &str, value: &str) {
        let rec = pax_record(key, value);
        w.write_all(&raw_header("pax", b'x', rec.len() as u64, 0o644))
            .unwrap();
        w.write_all(&rec).unwrap();
        pad(w, rec.len() as u64);
    }

    /// The release's entries, then `extra`'s raw blocks, then the end
    /// marker unless `extra` leaves the archive truncated on purpose.
    fn with_raw(path: &Path, end: bool, extra: impl FnOnce(&mut dyn std::io::Write)) {
        let file = std::fs::File::create(path).unwrap();
        let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        for (name, kind, mode, data) in release("2.0.0") {
            let k = if kind == tar::EntryType::Directory {
                b'5'
            } else {
                b'0'
            };
            gz.write_all(&raw_header(&name, k, data.len() as u64, mode))
                .unwrap();
            gz.write_all(&data).unwrap();
            pad(&mut gz, data.len() as u64);
        }
        extra(&mut gz);
        if end {
            gz.write_all(&[0u8; 1024]).unwrap();
        }
        gz.finish().unwrap();
    }

    fn stage_it(tarball: &Path, root: &Path) -> Result<()> {
        let lib = installed(&root.join("prefix"));
        let staged = swap::staged_path(&lib);
        stage_archive(open_download(tarball).unwrap(), &lib, &staged, TOP, "2.0.0")
    }

    #[test]
    fn a_hand_written_release_stages() {
        let root = scratch("raw-base");
        let t = root.join("a.tar.gz");
        with_raw(&t, true, |_| {});
        stage_it(&t, &root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_pax_path_with_dotdot_is_refused() {
        let root = scratch("raw-paxpath");
        let t = root.join("a.tar.gz");
        with_raw(&t, true, |w| {
            pax(
                w,
                "path",
                &format!("{TOP}/lib/workspacer-native/../../../escape"),
            );
            w.write_all(&raw_header(
                &format!("{TOP}/lib/workspacer-native/ok"),
                b'0',
                1,
                0o644,
            ))
            .unwrap();
            w.write_all(b"x").unwrap();
            pad(w, 1);
        });
        assert!(stage_it(&t, &root).is_err());
        assert!(!root.join("escape").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_gnu_long_name_with_dotdot_is_refused() {
        let root = scratch("raw-longname");
        let t = root.join("a.tar.gz");
        with_raw(&t, true, |w| {
            let long = format!(
                "{TOP}/lib/workspacer-native/{}/../../../../escape\0",
                "a".repeat(120)
            );
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::GNULongName);
            h.set_size(long.len() as u64);
            h.as_old_mut().name[..13].copy_from_slice(b"././@LongLink");
            h.set_cksum();
            w.write_all(h.as_bytes()).unwrap();
            w.write_all(long.as_bytes()).unwrap();
            pad(w, long.len() as u64);
            let mut f = tar::Header::new_gnu();
            f.set_entry_type(tar::EntryType::Regular);
            f.set_size(1);
            f.set_mode(0o644);
            f.as_old_mut().name[..5].copy_from_slice(b"short");
            f.set_cksum();
            w.write_all(f.as_bytes()).unwrap();
            w.write_all(b"x").unwrap();
            pad(w, 1);
        });
        assert!(stage_it(&t, &root).is_err());
        assert!(!root.join("escape").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_pax_global_header_is_refused() {
        let root = scratch("raw-global");
        let t = root.join("a.tar.gz");
        with_raw(&t, true, |w| {
            let rec = pax_record("comment", "hi");
            w.write_all(&raw_header(
                "pax_global_header",
                b'g',
                rec.len() as u64,
                0o644,
            ))
            .unwrap();
            w.write_all(&rec).unwrap();
            pad(w, rec.len() as u64);
        });
        assert!(stage_it(&t, &root).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_dot_prefixed_duplicate_is_refused() {
        let root = scratch("raw-dup");
        let t = root.join("a.tar.gz");
        with_raw(&t, true, |w| {
            w.write_all(&raw_header(
                &format!("./{TOP}/lib/workspacer-native/wks-shim"),
                b'0',
                1,
                0o644,
            ))
            .unwrap();
            w.write_all(b"x").unwrap();
            pad(w, 1);
        });
        assert!(format!("{:#}", stage_it(&t, &root).unwrap_err()).contains("twice"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unknown_and_contiguous_type_flags_are_refused() {
        for k in [b'7', b'Z', b'V', b'M'] {
            let root = scratch("raw-type");
            let t = root.join("a.tar.gz");
            with_raw(&t, true, |w| {
                w.write_all(&raw_header(
                    &format!("{TOP}/lib/workspacer-native/odd"),
                    k,
                    1,
                    0o644,
                ))
                .unwrap();
                w.write_all(b"x").unwrap();
                pad(w, 1);
            });
            assert!(stage_it(&t, &root).is_err(), "type {}", k as char);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// A PAX `size` record overrides the header's size field, so the cap
    /// counts the size the reader will consume. The data is never written:
    /// the entry is refused before any of it is read, so a truncated
    /// archive fails on the cap, not on the missing bytes.
    #[test]
    fn a_pax_size_over_the_cap_is_refused_before_its_data_is_read() {
        let root = scratch("raw-paxsize");
        let t = root.join("a.tar.gz");
        let big: u64 = MAX_BYTES + 64 * 1024 * 1024;
        with_raw(&t, false, |w| {
            pax(w, "size", &big.to_string());
            // The header says 0 bytes, outside lib/ (an entry that is
            // skipped, never unpacked).
            w.write_all(&raw_header(&format!("{TOP}/share/big"), b'0', 0, 0o644))
                .unwrap();
        });
        let error = format!("{:#}", stage_it(&t, &root).unwrap_err());
        assert!(error.contains("larger than 2 GiB"), "{error}");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
