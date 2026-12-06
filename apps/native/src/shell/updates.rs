//! Native self-update: follow the channel the build came from (a nightly
//! install tracks the rolling `nightly` prerelease, a stable one the latest
//! release), compare versions, download and verify the update, and install
//! it when the app quits.
//!
//! - Windows: the per-user NSIS installer, handed to a helper
//!   (`update_helper.ps1`) that installs after this process exits and
//!   relaunches it. The helper confirms it is running before the app quits,
//!   checks the installer's signer, exit code and installed version, and
//!   records each step in `state_dir()` for the next launch to report.
//! - macOS and Linux: the release package is checked against its SHA-256,
//!   staged beside the install (`stage`), and swapped in on quit (`swap`,
//!   `relaunch`), with the previous version kept for a rollback (`trial`).
//!   Only installs that can replace themselves do (`kind`); a package
//!   manager's copy is left to the package manager.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::Digest;
use std::{cmp::Ordering, path::PathBuf};

pub mod kind;
#[cfg(unix)]
pub mod relaunch;
#[cfg(unix)]
pub mod stage;
#[cfg(unix)]
pub mod swap;
#[cfg(unix)]
pub mod trial;

#[cfg(unix)]
pub use trial::RollbackOffer;
/// What About offers for rolling back (macOS and Linux only).
#[cfg(not(unix))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RollbackOffer {
    pub version: String,
    pub previous: PathBuf,
    pub blocked: Option<String>,
}

pub const RELEASES_URL: &str = "https://github.com/DJTouchette/workspacer/releases";
const REPO_API: &str = "https://api.github.com/repos/DJTouchette/workspacer/releases";
const RELEASE_DOWNLOADS: &str = "https://github.com/DJTouchette/workspacer/releases/download/";
/// Current installer name first; the pre-0.170 preview name stays accepted so
/// a release or nightly built before the rename still offers its installer.
const INSTALLER_PREFIXES: [&str; 2] =
    ["Workspacer-Setup-", "Workspacer-Native-Rust-Preview-Setup-"];
const INSTALLER_SUFFIX: &str = "-x64.exe";
/// Installers are ~30 MB; refuse anything absurd before writing it to disk.
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
/// macOS and Linux packages are larger (the AppImage carries the whole app).
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_PACKAGE_BYTES: u64 = 1024 * 1024 * 1024;
/// A `.sha256` file is one line; never read more than this of one.
pub const MAX_SIDECAR_BYTES: usize = 4 * 1024;
/// Downloads for macOS and Linux, under `state_dir()`.
pub const DOWNLOADS: &str = "downloads";
/// Present in `DOWNLOADS` (with the owner's pid) while an update is being
/// downloaded and staged; housekeeping then leaves the folder alone.
pub const PREPARING: &str = "PREPARING";
/// How long the Windows helper may spend checking the installer's
/// signature before a `verifying` state counts as stuck.
pub const VERIFY_GRACE: std::time::Duration = std::time::Duration::from_secs(120);
/// How long the window of a version on trial must stay up to be healthy.
pub const HEALTHY_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub fn of(version: &str) -> Self {
        if version.contains("-nightly") {
            Self::Nightly
        } else {
            Self::Stable
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }
    fn release_url(self) -> String {
        match self {
            Self::Stable => format!("{REPO_API}/latest"),
            Self::Nightly => format!("{REPO_API}/tags/nightly"),
        }
    }
}

/// Semver precedence: numeric core, then a release outranks its prereleases,
/// then prerelease identifiers left to right (numeric ones numerically).
/// `None` when either side is not a version (a development build).
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    fn parse(v: &str) -> Option<(Vec<u64>, Vec<&str>)> {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next()?;
        let (core, pre) = v.split_once('-').unwrap_or((v, ""));
        let core: Vec<u64> = core
            .split('.')
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        (core.len() == 3).then_some(())?;
        let pre = if pre.is_empty() {
            Vec::new()
        } else {
            pre.split('.').collect()
        };
        Some((core, pre))
    }
    let (ac, ap) = parse(a)?;
    let (bc, bp) = parse(b)?;
    Some(
        ac.cmp(&bc)
            .then_with(|| match (ap.is_empty(), bp.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => {
                    for (x, y) in ap.iter().zip(&bp) {
                        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => x.cmp(y),
                        };
                        if order != Ordering::Equal {
                            return order;
                        }
                    }
                    ap.len().cmp(&bp.len())
                }
            }),
    )
}

/// The Windows native installer in a GitHub release, with its version parsed
/// from the file name (the rolling nightly tag carries no version).
pub fn installer_asset(release: &Value) -> Option<Value> {
    release["assets"].as_array()?.iter().find_map(|asset| {
        let name = asset["name"].as_str()?;
        let version = INSTALLER_PREFIXES
            .iter()
            .find_map(|prefix| name.strip_prefix(prefix))?
            .strip_suffix(INSTALLER_SUFFIX)?;
        // The Electron nightly is also "Workspacer-Setup-<v>.exe"; only a
        // real version before "-x64.exe" is the native installer.
        compare(version, version)?;
        Some(json!({
            "name": name,
            "version": version,
            "url": asset["browser_download_url"],
            "size": asset["size"],
            // GitHub publishes "sha256:<hex>" per asset.
            "sha256": asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")),
        }))
    })
}

/// This platform's package in a release: the `.dmg` on macOS, the `.tar.gz`
/// on Linux, for this CPU. `os`/`arch` are `std::env::consts` values.
pub fn package_asset(release: &Value, os: &str, arch: &str) -> Option<Value> {
    package_asset_for(release, os, arch, false)
}

/// As `package_asset`; `appimage` picks the Linux AppImage instead of the
/// archive. Carries the size, GitHub's SHA-256 digest when it has one, and
/// the `.sha256` file published beside the package.
pub fn package_asset_for(release: &Value, os: &str, arch: &str, appimage: bool) -> Option<Value> {
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return None,
    };
    let (prefix, suffix) = match os {
        "macos" => ("Workspacer-", format!("-macos-{arch}.dmg")),
        "linux" if appimage => ("Workspacer-", format!("-linux-{arch}.AppImage")),
        "linux" => ("workspacer-", format!("-linux-{arch}.tar.gz")),
        _ => return None,
    };
    let assets = release["assets"].as_array()?;
    assets.iter().find_map(|asset| {
        let name = asset["name"].as_str()?;
        let version = name.strip_prefix(prefix)?.strip_suffix(&suffix)?;
        compare(version, version)?;
        // Only a download from this project's releases is ever opened.
        let url = asset["browser_download_url"]
            .as_str()
            .filter(|url| url.starts_with(RELEASE_DOWNLOADS))?;
        let sidecar = format!("{name}.sha256");
        let sha256_url = assets
            .iter()
            .find(|a| a["name"].as_str() == Some(sidecar.as_str()))
            .and_then(|a| a["browser_download_url"].as_str())
            .filter(|url| url.starts_with(RELEASE_DOWNLOADS));
        Some(json!({
            "name": name,
            "version": version,
            "url": url,
            "size": asset["size"],
            "sha256": asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")),
            "sha256_url": sha256_url,
        }))
    })
}

/// The version any native package in the release carries, for a rolling
/// nightly whose own platform's package is missing.
fn any_package_version(release: &Value) -> Option<String> {
    [
        ("macos", "aarch64"),
        ("macos", "x86_64"),
        ("linux", "x86_64"),
        ("linux", "aarch64"),
    ]
    .into_iter()
    .find_map(|(os, arch)| package_asset(release, os, arch))
    .and_then(|asset| asset["version"].as_str().map(str::to_owned))
}

/// What the Settings → About card shows, for an install of unknown kind
/// (only Windows installs itself).
pub fn check_result(installed: &str, release: &Value) -> Value {
    let kind = if cfg!(target_os = "windows") {
        kind::InstallKind::WindowsInstaller
    } else {
        kind::InstallKind::Manual {
            reason: String::new(),
        }
    };
    check_result_with(installed, release, &kind, None)
}

/// What the Settings → About card shows for an install of `kind`, where a
/// rollback left `skipped` behind.
pub fn check_result_with(
    installed: &str,
    release: &Value,
    kind: &kind::InstallKind,
    skipped: Option<&str>,
) -> Value {
    use kind::InstallKind;
    let channel = Channel::of(installed);
    let asset = installer_asset(release);
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let appimage = matches!(kind, InstallKind::AppImage { .. });
    let package = package_asset_for(release, os, arch, appimage);
    // The archive names the version even for an AppImage install.
    let named = package_asset(release, os, arch).or_else(|| package.clone());
    // This platform's own package names the version; the Windows installer
    // and the other platforms' packages stand in when it is missing.
    let latest = named
        .as_ref()
        .filter(|_| !cfg!(target_os = "windows"))
        .or(asset.as_ref())
        .and_then(|a| a["version"].as_str().map(str::to_owned))
        .or_else(|| any_package_version(release))
        .or_else(|| {
            release["tag_name"]
                .as_str()
                .filter(|t| *t != "nightly")
                .map(|t| t.trim_start_matches('v').to_owned())
        });
    // A version rolled back on this device is not offered again; a newer
    // one is.
    let skipped = skipped.filter(|s| latest.as_deref() == Some(*s));
    let newer = latest
        .as_deref()
        .and_then(|latest| compare(latest, installed))
        .map(|o| o == Ordering::Greater && skipped.is_none());
    let checksum = package
        .as_ref()
        .is_some_and(|p| p["sha256"].is_string() || p["sha256_url"].is_string());
    let same_version = package
        .as_ref()
        .is_some_and(|p| p["version"].as_str() == latest.as_deref());
    let self_updating = matches!(
        kind,
        InstallKind::Archive { .. } | InstallKind::AppImage { .. } | InstallKind::MacApp { .. }
    );
    let (installable, install_asset) = match kind {
        InstallKind::WindowsInstaller => (asset.is_some(), asset.clone()),
        _ if self_updating && cfg!(unix) && checksum && same_version => (true, package.clone()),
        _ => (false, asset.clone()),
    };
    let manual_reason = match kind {
        InstallKind::Manual { reason } if !reason.is_empty() => Some(reason.clone()),
        _ if self_updating && !installable && package.is_some() && !checksum => Some(
            "This release publishes no checksum for this package, so Workspacer does not install it itself."
                .to_owned(),
        ),
        _ => None,
    };
    json!({
        "channel": channel.label(),
        "installed": installed,
        "latest": latest,
        // null: the installed build is not a release version (development).
        "update_available": newer,
        "installable": installable,
        "asset": install_asset,
        "install": kind.label(),
        "package_hint": match kind {
            InstallKind::PackageManager { hint } => Some(hint.clone()),
            _ => None,
        },
        "manual_reason": manual_reason,
        "skipped": skipped,
        // Where the platform's package downloads from when the app cannot
        // install it itself.
        "download_url": package.as_ref().map(|p| p["url"].clone()),
        "release_url": release["html_url"],
    })
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .user_agent("Workspacer-Native")
        .timeout(std::time::Duration::from_secs(600))
        .connect_timeout(std::time::Duration::from_secs(20))
        .build()?)
}

pub async fn check(installed: &str) -> Result<Value> {
    let response = client()?
        .get(Channel::of(installed).release_url())
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        response.content_length().unwrap_or(0) <= 4 * 1024 * 1024,
        "Release response too large"
    );
    let release: Value = response.json().await?;
    #[cfg(unix)]
    let skipped = trial::skipped(&state_dir()?);
    #[cfg(not(unix))]
    let skipped: Option<String> = None;
    let kind = tokio::task::spawn_blocking(kind::current).await?;
    Ok(check_result_with(
        installed,
        &release,
        &kind,
        skipped.as_deref(),
    ))
}

/// `bytes` random bytes as hex, for folder names and nonces.
pub fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0u8; bytes];
    getrandom::getrandom(&mut buffer).map_err(|e| anyhow::anyhow!("No randomness: {e}"))?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

/// Download and verify the update an `Updates` result's `asset` names.
///
/// Windows: the installer, into a new randomly named folder in the user's
/// temporary folder. macOS and Linux: the package, checked against its
/// SHA-256 and staged beside the install; the result is the staged path.
pub async fn download(asset: &Value) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        download_package(asset).await
    }
    #[cfg(not(unix))]
    {
        download_installer(asset).await
    }
}

/// Stream `url` into a new file at `path`, refusing more than `size` bytes;
/// returns the SHA-256 of what was written.
async fn fetch_into(url: &str, path: &std::path::Path, size: u64, what: &str) -> Result<String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .with_context(|| format!("Could not create {}", path.display()))?;
    let mut response = client()?.get(url).send().await?.error_for_status()?;
    let mut hasher = sha2::Sha256::new();
    let mut written = 0u64;
    while let Some(chunk) = response.chunk().await? {
        written += chunk.len() as u64;
        if written > size {
            bail!("{what} is larger than published");
        }
        hasher.update(&chunk);
        std::io::Write::write_all(&mut file, &chunk)?;
    }
    file.sync_all()?;
    drop(file);
    ensure!(written == size, "{what} download was incomplete");
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Download the installer into a fresh temp directory, enforcing the
/// published size and, when GitHub provides it, the SHA-256 digest.
#[cfg_attr(unix, allow(dead_code))]
async fn download_installer(asset: &Value) -> Result<PathBuf> {
    let name = asset["name"].as_str().context("Installer has no name")?;
    ensure!(
        INSTALLER_PREFIXES.iter().any(|p| name.starts_with(p))
            && name.ends_with(INSTALLER_SUFFIX)
            && !name.contains(['/', '\\']),
        "Unexpected installer name"
    );
    let url = asset["url"].as_str().context("Installer has no URL")?;
    ensure!(
        url.starts_with(RELEASE_DOWNLOADS),
        "Installer is not hosted on the Workspacer release page"
    );
    let size = asset["size"].as_u64().context("Installer has no size")?;
    ensure!(
        size > 0 && size <= MAX_INSTALLER_BYTES,
        "Installer size is out of range"
    );
    // A new, unpredictable folder in the per-user temporary folder, created
    // here and nowhere else.
    let dir = std::env::temp_dir().join(format!("workspacer-native-update-{}", random_hex(16)?));
    std::fs::create_dir(&dir).context("Could not create the download folder")?;
    let path = dir.join(name);
    let actual = fetch_into(url, &path, size, "Installer").await?;
    if let Some(expected) = asset["sha256"].as_str() {
        ensure!(
            actual.eq_ignore_ascii_case(expected),
            "Installer checksum mismatch"
        );
    }
    Ok(path)
}

/// Where a package's SHA-256 comes from: GitHub's asset digest, else the
/// `.sha256` file published beside it. A package with neither is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checksum {
    Digest(String),
    Sidecar(String),
}

pub fn required_checksum(asset: &Value) -> Result<Checksum> {
    if let Some(digest) = asset["sha256"].as_str() {
        ensure!(is_sha256(digest), "The release's checksum is malformed");
        return Ok(Checksum::Digest(digest.to_ascii_lowercase()));
    }
    match asset["sha256_url"].as_str() {
        Some(url) if url.starts_with(RELEASE_DOWNLOADS) => Ok(Checksum::Sidecar(url.to_owned())),
        Some(_) => bail!("The checksum is not hosted on the Workspacer release page"),
        None => bail!(
            "This release publishes no SHA-256 for this package, so Workspacer will not install it. Download it from the release page instead."
        ),
    }
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Add a chunk of a `.sha256` file to `buffer`, refusing more than
/// `MAX_SIDECAR_BYTES` in all, whatever the server said it would send.
pub fn take_sidecar_chunk(buffer: &mut Vec<u8>, chunk: &[u8]) -> Result<()> {
    ensure!(
        buffer.len() + chunk.len() <= MAX_SIDECAR_BYTES,
        "The checksum file is larger than {MAX_SIDECAR_BYTES} bytes"
    );
    buffer.extend_from_slice(chunk);
    Ok(())
}

/// The checksum in a `sha256sum` line (`<hex>  <name>` or `<hex> *<name>`),
/// which must name `name` when it names a file at all.
pub fn parse_sidecar(text: &str, name: &str) -> Result<String> {
    let line = text.lines().next().unwrap_or_default();
    let mut words = line.split_whitespace();
    let digest = words.next().unwrap_or_default();
    ensure!(is_sha256(digest), "The checksum file is malformed");
    if let Some(file) = words.next() {
        let file = file.trim_start_matches('*');
        ensure!(
            file.rsplit('/').next() == Some(name),
            "The checksum file is for {file}, not {name}"
        );
    }
    Ok(digest.to_ascii_lowercase())
}

#[cfg_attr(not(unix), allow(dead_code))]
async fn fetch_sidecar(url: &str, name: &str) -> Result<String> {
    let mut response = client()?.get(url).send().await?.error_for_status()?;
    let mut buffer = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        take_sidecar_chunk(&mut buffer, &chunk)?;
    }
    parse_sidecar(&String::from_utf8_lossy(&buffer), name)
}

/// The exact file name of this platform's package at `version`.
#[cfg(unix)]
fn package_name(version: &str, kind: &kind::InstallKind) -> Option<String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return None,
    };
    match kind {
        kind::InstallKind::Archive { .. } => {
            Some(format!("workspacer-{version}-linux-{arch}.tar.gz"))
        }
        kind::InstallKind::AppImage { .. } => {
            Some(format!("Workspacer-{version}-linux-{arch}.AppImage"))
        }
        kind::InstallKind::MacApp { .. } => Some(format!("Workspacer-{version}-macos-{arch}.dmg")),
        _ => None,
    }
}

/// An update being downloaded and staged by this process: the `PREPARING`
/// marker (with this pid) keeps housekeeping, here or in another launch,
/// away from the downloads folder and the staged copy until it is dropped.
#[cfg(unix)]
pub(crate) struct Preparing {
    marker: PathBuf,
}

#[cfg(unix)]
static PREPARING_HERE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(unix)]
impl Preparing {
    /// Create `downloads/` (0700) under `dir` and mark it.
    pub(crate) fn start(dir: &std::path::Path) -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let downloads = dir.join(DOWNLOADS);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&downloads)
            .context("Could not create the downloads folder")?;
        std::fs::set_permissions(&downloads, std::fs::Permissions::from_mode(0o700))?;
        let marker = downloads.join(PREPARING);
        std::fs::write(&marker, std::process::id().to_string())?;
        PREPARING_HERE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Self { marker })
    }

    /// A new folder no one else could have predicted or created.
    pub(crate) fn folder(&self) -> Result<PathBuf> {
        use std::os::unix::fs::DirBuilderExt;
        let downloads = self.marker.parent().context("No downloads folder")?;
        let folder = downloads.join(random_hex(16)?);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .context("Could not create a download folder")?;
        Ok(folder)
    }
}

#[cfg(unix)]
impl Drop for Preparing {
    fn drop(&mut self) {
        if PREPARING_HERE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            let _ = std::fs::remove_file(&self.marker);
        }
    }
}

/// Whether this process is preparing an update right now.
#[cfg(unix)]
pub fn preparing_here() -> bool {
    PREPARING_HERE.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// Whether a live process (this one included) marked `downloads` as in use.
#[cfg(unix)]
pub fn preparing_elsewhere(downloads: &std::path::Path) -> bool {
    let Ok(text) = std::fs::read_to_string(downloads.join(PREPARING)) else {
        return false;
    };
    let Ok(pid) = text.trim().parse::<libc::pid_t>() else {
        return false;
    };
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0
        && unsafe {
            libc::kill(pid, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
}

/// Download this platform's package, verify its size and SHA-256, and stage
/// it beside the install.
#[cfg(unix)]
async fn download_package(asset: &Value) -> Result<PathBuf> {
    let kind = tokio::task::spawn_blocking(kind::current).await?;
    let state = state_dir()?;
    swap::ensure_no_journal(&state)?;
    if kind.target().is_none() {
        match kind {
            kind::InstallKind::PackageManager { hint } => bail!("{hint}"),
            kind::InstallKind::Manual { reason } => bail!("{reason}"),
            _ => bail!("This install cannot update itself"),
        }
    }
    let name = asset["name"]
        .as_str()
        .context("The update has no name")?
        .to_owned();
    let version = asset["version"]
        .as_str()
        .context("The update has no version")?
        .to_owned();
    compare(&version, &version).context("The update has no valid version")?;
    ensure!(
        package_name(&version, &kind).as_deref() == Some(name.as_str()),
        "Unexpected package name"
    );
    let url = asset["url"].as_str().context("The update has no URL")?;
    ensure!(
        url.starts_with(RELEASE_DOWNLOADS),
        "The update is not hosted on the Workspacer release page"
    );
    let size = asset["size"].as_u64().context("The update has no size")?;
    ensure!(
        size > 0 && size <= MAX_PACKAGE_BYTES,
        "The update's size is out of range"
    );
    let expected = match required_checksum(asset)? {
        Checksum::Digest(digest) => digest,
        Checksum::Sidecar(url) => fetch_sidecar(&url, &name).await?,
    };
    let preparing = Preparing::start(&state)?;
    let folder = preparing.folder()?;
    let path = folder.join(&name);
    let result = async {
        let actual = fetch_into(url, &path, size, "The update").await?;
        ensure!(
            actual.eq_ignore_ascii_case(&expected),
            "The update's checksum does not match the release"
        );
        let staged = tokio::task::spawn_blocking(move || {
            stage::stage(&state, &kind, &path, &expected, &version, &name)
        })
        .await??;
        Ok(staged)
    }
    .await;
    let _ = std::fs::remove_dir_all(&folder);
    drop(preparing);
    result
}

/// Where the helper records its progress and log: outside the install folder
/// (which it replaces) and the temp download (which it deletes), so the next
/// launch can report what happened.
pub fn state_dir() -> Result<PathBuf> {
    let base = directories::BaseDirs::new().context("Cannot locate the local data directory")?;
    // Updates are recorded wherever the app's data lives: the preview
    // folder until the app has been able to rename it.
    let root = crate::shell::data_dir::located(base.data_local_dir());
    Ok(root.join("updates"))
}

pub(crate) const STATE_FILE: &str = "last-update.json";
const SEEN_FILE: &str = "last-update.seen.json";
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const PLAN_FILE: &str = "last-update-plan.json";
const LOG_FILE: &str = "last-update.log";
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const OUTPUT_FILE: &str = "last-update-output.log";
/// Deletes all but the newest `keep` helper output captures in `dir`. Each
/// handoff makes one and nothing removed them; a capture a running helper
/// still holds open fails to delete and is left for the next handoff.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn prune_outputs(dir: &std::path::Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut outputs: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(&format!("-{OUTPUT_FILE}")))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    outputs.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in outputs.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

/// The helper script. Constant text: paths and arguments travel in the plan.
pub const HELPER_SCRIPT: &str = include_str!("update_helper.ps1");

/// How long each helper step may take.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// The helper must report that it is waiting before the app quits.
    pub ready: std::time::Duration,
    /// The app closing, including an unsaved-edits question.
    pub app_exit: std::time::Duration,
    /// Other processes running from the install folder.
    pub siblings: std::time::Duration,
    pub install: std::time::Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        use std::time::Duration;
        Self {
            ready: Duration::from_secs(30),
            app_exit: Duration::from_secs(15 * 60),
            siblings: Duration::from_secs(60),
            install: Duration::from_secs(10 * 60),
        }
    }
}

/// What the installer helper is handed (was `Handoff`): everything it needs
/// to replace the running app and start it again.
#[derive(Clone, Debug)]
pub struct InstallerHelper {
    /// The process the helper waits for.
    pub pid: u32,
    pub installer: PathBuf,
    /// The version the installer must leave in `build-stamp.json`.
    pub expected_version: String,
    /// The executable to relaunch; its folder is the install folder.
    pub exe: PathBuf,
    /// Relaunch arguments, exactly as this process received them.
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub state_dir: PathBuf,
    pub powershell: PathBuf,
    pub timeouts: Timeouts,
    /// macOS and Linux: put the kept previous version back (`installer` is
    /// its path) instead of installing an update.
    pub rollback: bool,
}

impl InstallerHelper {
    /// Replace this process: its executable, arguments and working directory.
    pub fn current(installer: PathBuf, expected_version: &str) -> Result<Self> {
        let args = std::env::args_os()
            .skip(1)
            .map(|arg| {
                arg.into_string()
                    .map_err(|_| anyhow::anyhow!("A launch argument is not valid Unicode"))
            })
            .collect::<Result<Vec<_>>>()?;
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        Ok(Self {
            pid: std::process::id(),
            installer,
            expected_version: expected_version.to_owned(),
            exe: std::env::current_exe()?,
            args,
            cwd: std::env::current_dir()?,
            state_dir: state_dir()?,
            // Never resolved through PATH or the app's own folder.
            powershell: PathBuf::from(system_root)
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            timeouts: Timeouts::default(),
            rollback: false,
        })
    }

    pub fn install_dir(&self) -> Result<PathBuf> {
        Ok(self
            .exe
            .parent()
            .context("The app has no install folder")?
            .to_path_buf())
    }

    pub fn state_file(&self) -> PathBuf {
        self.state_dir.join(STATE_FILE)
    }

    pub fn log_file(&self) -> PathBuf {
        self.state_dir.join(LOG_FILE)
    }

    /// The JSON plan the helper script reads.
    pub fn plan(&self, nonce: &str) -> Result<Value> {
        ensure!(
            compare(&self.expected_version, &self.expected_version).is_some(),
            "The update has no valid version"
        );
        let text = |path: &std::path::Path| {
            path.to_str()
                .map(str::to_owned)
                .context("A path is not valid Unicode")
        };
        let millis = |d: std::time::Duration| d.as_millis().min(i32::MAX as u128) as u64;
        Ok(json!({
            "nonce": nonce,
            "parentId": self.pid,
            "installer": text(&self.installer)?,
            "exe": text(&self.exe)?,
            "installDir": text(&self.install_dir()?)?,
            "arguments": windows_command_line(&self.args),
            "cwd": text(&self.cwd)?,
            "expected": self.expected_version,
            "state": text(&self.state_file())?,
            "log": text(&self.log_file())?,
            "appExitMs": millis(self.timeouts.app_exit),
            "siblingMs": millis(self.timeouts.siblings),
            "installMs": millis(self.timeouts.install),
        }))
    }
}

/// Join arguments into a Windows command line that `CommandLineToArgvW` and
/// the Microsoft C runtime split back into exactly the same arguments.
pub fn windows_command_line(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
                return arg.clone();
            }
            let mut quoted = String::from('"');
            let mut backslashes = 0;
            for c in arg.chars() {
                match c {
                    '\\' => backslashes += 1,
                    '"' => {
                        quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                        quoted.push('"');
                        backslashes = 0;
                    }
                    c => {
                        quoted.extend(std::iter::repeat_n('\\', backslashes));
                        quoted.push(c);
                        backslashes = 0;
                    }
                }
            }
            quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
            quoted.push('"');
            quoted
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The helper's last recorded state, if it belongs to this hand-off.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn read_state(path: &std::path::Path, nonce: &str) -> Option<Value> {
    let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    (value["nonce"] == nonce).then_some(value)
}

/// The cached, verified download was removed (for example by temp cleanup).
/// The UI may discard this cache entry and offer a fresh download.
#[derive(Debug)]
pub struct MissingInstaller;
impl std::fmt::Display for MissingInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The downloaded installer is no longer available. Choose Install and restart to download it again.")
    }
}
impl std::error::Error for MissingInstaller {}

/// A successful handoff retains a live process/readiness probe. Dropping it
/// must not terminate the detached helper when the app exits.
pub struct ReadyHelper {
    probe: Box<dyn FnMut() -> Result<bool> + Send>,
    /// Withdraws the handoff where that is possible (macOS and Linux).
    cancel: Option<Box<dyn FnOnce() + Send>>,
}
impl ReadyHelper {
    pub fn is_waiting(&mut self) -> Result<bool> {
        (self.probe)()
    }

    /// A handoff that can be withdrawn before the app quits.
    pub fn with_cancel(
        probe: impl FnMut() -> Result<bool> + Send + 'static,
        cancel: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            probe: Box::new(probe),
            cancel: Some(Box::new(cancel)),
        }
    }

    pub fn can_cancel(&self) -> bool {
        self.cancel.is_some()
    }

    /// Withdraw the handoff: nothing installs when the app later quits.
    /// Returns whether there was anything to withdraw (the Windows helper
    /// cannot be: it installs whenever the app closes).
    pub fn cancel(&mut self) -> bool {
        match self.cancel.take() {
            Some(cancel) => {
                cancel();
                true
            }
            None => false,
        }
    }

    #[cfg(feature = "ui-tests")]
    pub fn for_test(probe: impl FnMut() -> Result<bool> + Send + 'static) -> Self {
        Self {
            probe: Box::new(probe),
            cancel: None,
        }
    }
}

/// Until readiness is committed, every error must stop and reap the helper.
/// std::process::Child alone detaches on drop and would leave an unacknowledged
/// update armed for a later ordinary app exit.
#[cfg(windows)]
struct StartingHelper(Option<std::process::Child>);
#[cfg(windows)]
impl std::ops::Deref for StartingHelper {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().unwrap()
    }
}
#[cfg(windows)]
impl std::ops::DerefMut for StartingHelper {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().unwrap()
    }
}
#[cfg(windows)]
impl Drop for StartingHelper {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Start the hidden helper and wait until it holds a handle to this process.
/// Only then may the caller quit; any error means the helper is not running
/// and the app must stay open.
pub fn hand_off(handoff: &InstallerHelper) -> Result<ReadyHelper> {
    start_helper(handoff).inspect_err(|error| {
        #[cfg(windows)]
        {
            use std::io::Write;
            if let Ok(mut log) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(handoff.log_file())
            {
                let _ = writeln!(
                    log,
                    "{} app {} handoff refused: {error:#}",
                    chrono::Utc::now().to_rfc3339(),
                    handoff.pid
                );
            }
        }
        #[cfg(not(windows))]
        let _ = error;
    })
}

fn start_helper(handoff: &InstallerHelper) -> Result<ReadyHelper> {
    #[cfg(target_os = "windows")]
    {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        // No console window; stdin/stdout are redirected. Do not combine
        // DETACHED_PROCESS with CREATE_NO_WINDOW: Windows ignores the latter
        // in that combination. This flag choice alone is not a root-cause proof.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        // Leave any job the app runs in, which may end its members with it.
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const ERROR_ACCESS_DENIED: i32 = 5;

        if !handoff.installer.is_file() {
            return Err(MissingInstaller.into());
        }
        ensure!(
            handoff.exe.is_file(),
            "The installed application is unavailable; update manually."
        );
        ensure!(
            handoff.cwd.is_dir(),
            "The original working directory is unavailable; restart from an existing directory before updating."
        );
        std::fs::create_dir_all(&handoff.state_dir)
            .context("Could not create the update state folder")?;
        let nonce = format!(
            "{}-{}",
            handoff.pid,
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        );
        let plan = handoff.plan(&nonce)?;
        let plan_file = handoff.state_dir.join(format!("{nonce}-{PLAN_FILE}"));
        std::fs::write(&plan_file, serde_json::to_vec_pretty(&plan)?)
            .context("Could not write the update plan")?;
        let state_file = handoff.state_file();
        // Another accepted helper may own the shared outcome. Its mutex and
        // nonce protect the receipt; a new attempt must not erase its state.
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(handoff.log_file())
            .context("Could not create the update log")?;
        writeln!(
            log,
            "{} app {} handing off {} (version {}) for {}",
            chrono::Utc::now().to_rfc3339(),
            handoff.pid,
            handoff.installer.display(),
            handoff.expected_version,
            handoff.exe.display()
        )?;
        drop(log);
        prune_outputs(&handoff.state_dir, 1);
        let output_path = handoff.state_dir.join(format!("{nonce}-{OUTPUT_FILE}"));
        let output = std::fs::File::create(&output_path)?;
        let spawn = |flags: u32| -> std::io::Result<std::process::Child> {
            std::process::Command::new(&handoff.powershell)
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-Command",
                    HELPER_SCRIPT,
                ])
                .env("WKS_UPDATE_PLAN", &plan_file)
                // Started from PowerShell 7, this app inherits its module
                // path, and Windows PowerShell 5.1 then fails to load 7's
                // Microsoft.PowerShell.Security (Get-AuthenticodeSignature).
                // Without the variable, 5.1 builds its own default path.
                .env_remove("PSModulePath")
                .current_dir(&handoff.state_dir)
                .stdin(std::process::Stdio::null())
                .stdout(output.try_clone()?)
                .stderr(output.try_clone()?)
                .creation_flags(flags)
                .spawn()
        };
        let base = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        let child = match spawn(base | CREATE_BREAKAWAY_FROM_JOB) {
            Ok(child) => child,
            // A helper still owned by the launcher's job may be killed with
            // this app. Never report ready and reproduce the close-only bug.
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
                bail!(
                    "Windows prevented the update helper from running independently (launcher or policy restriction). Keep Workspacer open, or close it and run {} manually.",
                    handoff.installer.display()
                );
            }
            Err(error) => return Err(error).context("Could not start the installer helper"),
        };
        let mut child = StartingHelper(Some(child));
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(handoff.log_file())?;
        writeln!(log, "helper {} started; job breakaway: true", child.id())?;
        drop(log);
        let detail = |state: Option<Value>| {
            state
                .and_then(|s| s["detail"].as_str().map(str::to_owned))
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| format!("see {}", output_path.display()))
        };
        let deadline = std::time::Instant::now() + handoff.timeouts.ready;
        loop {
            let state = read_state(&state_file, &nonce);
            match state.as_ref().and_then(|s| s["state"].as_str()) {
                Some("waiting") => {
                    // Leave ample time for joined backend shutdown. Once this
                    // expires, the UI must not start a competing helper.
                    let reserve = std::time::Duration::from_secs(120);
                    let safe_wait = handoff
                        .timeouts
                        .app_exit
                        .checked_sub(reserve)
                        .filter(|duration| !duration.is_zero())
                        .unwrap_or(handoff.timeouts.app_exit / 2);
                    let expires = std::time::Instant::now() + safe_wait;
                    let mut process = child.0.take().unwrap();
                    return Ok(ReadyHelper {
                        probe: Box::new(move || {
                            Ok(std::time::Instant::now() < expires
                                && process.try_wait()?.is_none()
                                && read_state(&state_file, &nonce)
                                    .is_some_and(|s| s["state"] == "waiting"))
                        }),
                        cancel: None,
                    });
                }
                Some("failed") => bail!("The installer helper failed: {}", detail(state)),
                _ => {}
            }
            if let Some(status) = child.try_wait()? {
                bail!(
                    "The installer helper exited ({status}) before it was ready: {}",
                    detail(read_state(&state_file, &nonce))
                );
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "The installer helper did not start within {} seconds",
                    handoff.timeouts.ready.as_secs()
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    #[cfg(unix)]
    {
        relaunch::arm(handoff)
    }
    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = handoff;
        bail!(
            "In-app install is not available here; download this platform's build from the release page"
        )
    }
}

/// What the last update did, once: a finished update (or one whose helper
/// stopped without finishing) is reported and then marked seen.
pub fn take_outcome(state_dir: &std::path::Path) -> Option<Value> {
    let path = state_dir.join(STATE_FILE);
    let mut value: Value = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    let age = chrono::DateTime::parse_from_rfc3339(value["time"].as_str().unwrap_or_default())
        .map(|time| chrono::Utc::now().signed_duration_since(time))
        .unwrap_or(chrono::TimeDelta::MAX);
    let stale = |limit: Timeouts| match value["state"].as_str() {
        Some("waiting") => {
            age > chrono::TimeDelta::from_std(limit.app_exit + limit.ready)
                .unwrap_or(chrono::TimeDelta::MAX)
        }
        // The helper checks the installer's signature here; a state that
        // stays longer was left by a helper that stopped.
        Some("verifying") => {
            age > chrono::TimeDelta::from_std(VERIFY_GRACE).unwrap_or(chrono::TimeDelta::MAX)
        }
        Some("installing") => {
            age > chrono::TimeDelta::from_std(limit.install + limit.siblings)
                .unwrap_or(chrono::TimeDelta::MAX)
        }
        _ => false,
    };
    match value["state"].as_str() {
        Some("succeeded" | "failed") => {}
        _ if stale(Timeouts::default()) => {
            let step = value["state"].as_str().unwrap_or("starting").to_owned();
            value["state"] = json!("failed");
            value["detail"] = json!(format!(
                "The update helper stopped while {step} and did not finish."
            ));
        }
        // Still in progress (or unreadable): leave it for the helper.
        _ => return None,
    }
    let _ = std::fs::rename(&path, state_dir.join(SEEN_FILE));
    Some(value)
}

/// A release check (`check`) as Settings → About reads it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateCheck {
    /// `None` on a development build: versions cannot be compared.
    pub update_available: Option<bool>,
    /// This app can download and run the installer itself.
    pub installable: bool,
    pub latest: Option<String>,
    pub release_url: Option<String>,
    /// This platform's package, where the app cannot install it itself.
    pub download_url: Option<String>,
    /// The installer asset a `DownloadUpdate` fetches, as the check found it.
    pub asset: Value,
    /// How this copy was installed (`kind::InstallKind::label`).
    pub install: String,
    /// A package manager's copy: how to update it.
    pub package_hint: Option<String>,
    /// Why this copy does not install the update itself.
    pub manual_reason: Option<String>,
    /// The latest version, rolled back on this device and not offered.
    pub skipped: Option<String>,
}

/// A downloaded, verified installer (`ShellRequest::DownloadUpdate`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Downloaded {
    pub installer: Option<String>,
    pub version: Option<String>,
}

/// The About card line for the last update's recorded outcome.
pub fn outcome_notice(outcome: &Value) -> String {
    let version = outcome["expected"].as_str().unwrap_or("the new version");
    match outcome["state"].as_str() {
        Some("succeeded") => format!("Updated to {version}."),
        _ => {
            let detail = outcome["detail"]
                .as_str()
                .filter(|d| !d.is_empty())
                .unwrap_or("The update did not finish.");
            match outcome["log"].as_str() {
                Some(log) => format!("Update to {version} failed: {detail} Log: {log}"),
                None => format!("Update to {version} failed: {detail}"),
            }
        }
    }
}

/// Sentences for About from launch-time update work (a recovered swap).
static LAUNCH_NOTICES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(unix)]
fn launch_notice(notice: String) {
    tracing::warn!("{notice}");
    LAUNCH_NOTICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(notice);
}

/// What launch-time update work has to say, once.
pub fn take_launch_notices() -> Vec<String> {
    std::mem::take(&mut *LAUNCH_NOTICES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// First thing at launch, before anything reads the install: finish or undo
/// a swap an earlier run left half-done (macOS and Linux).
pub fn recover_at_launch() {
    #[cfg(unix)]
    {
        let Ok(dir) = state_dir() else {
            return;
        };
        match trial::recover(&dir) {
            Ok(Some(notice)) => launch_notice(notice),
            Ok(None) => {}
            Err(error) => launch_notice(format!("{error:#}")),
        }
    }
}

/// Once this process owns its data folder (`database` is the session
/// database it opens, if any): count this start of a version on trial.
/// `Some(exe)` means the version on trial was rolled back and `exe` (the
/// kept version) must be started instead of this one.
pub fn launch(database: Option<PathBuf>) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        if let Some(database) = &database {
            trial::set_database(database.clone());
        }
        let dir = state_dir().ok()?;
        let launch = trial::on_launch(
            &dir,
            &installed_version(),
            database.as_deref(),
            std::process::id(),
            swap::Steps::default(),
        );
        // Clearing what earlier updates left can wait for a quiet thread.
        let _ = std::thread::Builder::new()
            .name("wks-update-housekeeping".into())
            .spawn(move || {
                trial::housekeeping(
                    &dir,
                    &kind::current(),
                    preparing_here() || relaunch::is_armed(),
                )
            });
        match launch {
            trial::Launch::RolledBack { exe } => Some(exe),
            trial::Launch::Continue => None,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = database;
        None
    }
}

/// The main window is up: a start of a version on trial becomes healthy
/// when it stays up `trial::HEALTHY_AFTER` (`mark_healthy`) or quits
/// normally (`after_quit`).
pub fn window_came_up() {
    #[cfg(unix)]
    trial::window_came_up();
}

/// The window has stayed up long enough.
pub fn mark_healthy() {
    #[cfg(unix)]
    if let Ok(dir) = state_dir() {
        trial::mark_healthy(&dir, &installed_version(), std::process::id());
    }
}

/// The quit hook, after the engine has stopped: a normal quit after the
/// window came up is healthy, and an armed update or rollback is swapped in.
pub fn after_quit() {
    #[cfg(unix)]
    {
        if trial::window_is_up() {
            mark_healthy();
        }
        if let Some(Err(error)) = relaunch::perform_armed() {
            tracing::error!("update not installed: {error:#}");
            eprintln!("Update not installed: {error:#}");
        }
    }
}

/// The kept version About offers to roll back to (macOS and Linux).
pub fn rollback_offer() -> Option<RollbackOffer> {
    #[cfg(unix)]
    {
        trial::rollback_offer(&state_dir().ok()?, &installed_version())
    }
    #[cfg(not(unix))]
    None
}

/// A rollback (or a refused one) since the last launch, reported once.
pub fn take_trial_notice() -> Option<String> {
    #[cfg(unix)]
    {
        trial::take_notice(&state_dir().ok()?)
    }
    #[cfg(not(unix))]
    None
}

/// The installer records the release independently of Cargo's crate version.
pub fn installed_version() -> String {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION
        .get_or_init(|| {
            std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|p| p.join("build-stamp.json")))
                // In a macOS app bundle, codesign treats everything in
                // Contents/MacOS as code, so the stamp sits in Resources.
                .map(|p| {
                    let bundled = p.parent().map(|d| d.join("../Resources/build-stamp.json"));
                    match bundled {
                        Some(b) if cfg!(target_os = "macos") && !p.exists() && b.exists() => b,
                        _ => p,
                    }
                })
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["version"].as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{} (development build)", env!("CARGO_PKG_VERSION")))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handoff_keeps_only_the_newest_helper_captures() {
        let dir = std::env::temp_dir().join(format!(
            "wks-update-outputs-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (index, name) in ["1-1", "2-2", "3-3"].iter().enumerate() {
            let path = dir.join(format!("{name}-{OUTPUT_FILE}"));
            std::fs::write(&path, "x").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old + std::time::Duration::from_secs(index as u64))
                .unwrap();
        }
        std::fs::write(dir.join(LOG_FILE), "kept").unwrap();
        prune_outputs(&dir, 1);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, [format!("3-3-{OUTPUT_FILE}"), LOG_FILE.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn versions_order_like_semver_including_nightly_stamps() {
        let gt = |a, b| compare(a, b) == Some(Ordering::Greater);
        assert!(gt(
            "0.169.0-nightly.202610021714",
            "0.169.0-nightly.202610021432"
        ));
        assert!(gt(
            "0.170.0-nightly.202610030800",
            "0.169.0-nightly.202610021714"
        ));
        assert!(
            gt("0.169.0", "0.169.0-nightly.202610021714"),
            "a release outranks its nightlies"
        );
        assert!(gt("v0.169.1", "0.169.0"));
        assert!(gt("0.169.10", "0.169.9"), "numeric, not lexical");
        assert_eq!(compare("0.169.0", "v0.169.0"), Some(Ordering::Equal));
        assert_eq!(compare("0.169.0 (development build)", "0.169.0"), None);
        assert_eq!(
            Channel::of("0.169.0-nightly.202610021714"),
            Channel::Nightly
        );
        assert_eq!(Channel::of("0.169.0"), Channel::Stable);
    }

    #[test]
    fn nightly_check_reads_the_installer_name_and_digest() {
        let release = json!({
            "tag_name": "nightly",
            "html_url": "https://github.com/DJTouchette/workspacer/releases/tag/nightly",
            "assets": [
                {"name":"Workspacer-Setup-0.169.0-nightly.202610031714.exe","size":1},
                {"name":"Workspacer-Native-Rust-Preview-Setup-0.169.0-nightly.202610031714-x64.exe",
                 "size": 28427608, "digest": "sha256:abc123",
                 "browser_download_url":"https://github.com/DJTouchette/workspacer/releases/download/nightly/x.exe"}
            ]
        });
        let result = check_result("0.169.0-nightly.202610021714", &release);
        assert_eq!(result["channel"], "nightly");
        assert_eq!(result["latest"], "0.169.0-nightly.202610031714");
        assert_eq!(result["update_available"], true);
        assert_eq!(result["asset"]["sha256"], "abc123");
        assert_eq!(result["asset"]["size"], 28427608);
        let same = check_result("0.169.0-nightly.202610031714", &release);
        assert_eq!(same["update_available"], false);
        // A stable release without a native installer still reports its tag.
        let stable = check_result("0.168.0", &json!({"tag_name":"v0.169.0","assets":[]}));
        assert_eq!(stable["latest"], "0.169.0");
        assert_eq!(stable["update_available"], true);
        assert_eq!(stable["installable"], false);
        let dev = check_result("0.169.0 (development build)", &release);
        assert!(dev["update_available"].is_null());
    }

    #[test]
    fn each_platform_finds_its_own_package_and_any_package_names_the_version() {
        let base = "https://github.com/DJTouchette/workspacer/releases/download/v0.171.0";
        let release = json!({
            "tag_name": "nightly",
            "assets": [
                {"name":"workspacer-0.171.0-linux-x64.tar.gz","browser_download_url":format!("{base}/workspacer-0.171.0-linux-x64.tar.gz")},
                {"name":"workspacer-0.171.0-linux-x64.tar.gz.sha256","browser_download_url":format!("{base}/x.sha256")},
                {"name":"workspacer-0.171.0-linux-arm64.tar.gz","browser_download_url":format!("{base}/workspacer-0.171.0-linux-arm64.tar.gz")},
                {"name":"Workspacer-0.171.0-macos-arm64.dmg","browser_download_url":format!("{base}/Workspacer-0.171.0-macos-arm64.dmg")},
                {"name":"Workspacer-0.171.0-macos-x64.dmg","browser_download_url":"https://example.invalid/elsewhere.dmg"},
                {"name":"workspacer-server-0.171.0-linux-x64.tar.gz","browser_download_url":format!("{base}/server.tar.gz")}
            ]
        });
        let linux = package_asset(&release, "linux", "x86_64").unwrap();
        assert_eq!(linux["name"], "workspacer-0.171.0-linux-x64.tar.gz");
        assert_eq!(linux["version"], "0.171.0");
        assert_eq!(
            package_asset(&release, "linux", "aarch64").unwrap()["name"],
            "workspacer-0.171.0-linux-arm64.tar.gz"
        );
        assert_eq!(
            package_asset(&release, "macos", "aarch64").unwrap()["version"],
            "0.171.0"
        );
        // A download outside this project's releases is never offered.
        assert!(package_asset(&release, "macos", "x86_64").is_none());
        assert!(package_asset(&release, "windows", "x86_64").is_none());
        assert!(package_asset(&release, "linux", "riscv64").is_none());
        // No Windows installer in this nightly: the version still resolves.
        let result = check_result("0.170.1", &release);
        assert_eq!(result["latest"], "0.171.0");
        assert_eq!(result["update_available"], true);
    }

    #[test]
    fn the_renamed_installer_is_found_beside_electron_assets() {
        let release = json!({
            "tag_name": "v0.170.0",
            "assets": [
                {"name":"Workspacer.Setup.0.170.0.exe","size":1},
                {"name":"Workspacer-Setup-0.170.0-nightly.202611130800.exe","size":1},
                {"name":"Workspacer-Setup-0.170.0-x64.exe","size":2,
                 "browser_download_url":"https://example.invalid/w.exe"}
            ]
        });
        let asset = installer_asset(&release).unwrap();
        assert_eq!(asset["name"], "Workspacer-Setup-0.170.0-x64.exe");
        assert_eq!(asset["version"], "0.170.0");
        let result = check_result("0.169.0", &release);
        assert_eq!(result["latest"], "0.170.0");
        assert_eq!(result["update_available"], true);
    }

    /// The argument splitting the C runtime and `CommandLineToArgvW` apply.
    fn split_windows(line: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut chars = line.chars().peekable();
        loop {
            while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                chars.next();
            }
            if chars.peek().is_none() {
                return args;
            }
            let (mut arg, mut quoted) = (String::new(), false);
            while let Some(&c) = chars.peek() {
                if !quoted && (c == ' ' || c == '\t') {
                    break;
                }
                chars.next();
                match c {
                    '\\' => {
                        let mut count = 1;
                        while chars.peek() == Some(&'\\') {
                            chars.next();
                            count += 1;
                        }
                        if chars.peek() == Some(&'"') {
                            arg.extend(std::iter::repeat_n('\\', count / 2));
                            if count % 2 == 1 {
                                chars.next();
                                arg.push('"');
                            }
                        } else {
                            arg.extend(std::iter::repeat_n('\\', count));
                        }
                    }
                    '"' if quoted && chars.peek() == Some(&'"') => {
                        chars.next();
                        arg.push('"');
                    }
                    '"' => quoted = !quoted,
                    c => arg.push(c),
                }
            }
            args.push(arg);
        }
    }

    #[test]
    fn relaunch_command_line_round_trips_every_argument() {
        let cases: Vec<Vec<String>> = vec![
            vec![],
            vec!["--local".into()],
            vec![
                "--rust-local-dir".into(),
                r"C:\Users\o'neil\Work Dir\".into(),
                r#"say "hi""#.into(),
                String::new(),
                r#"\\server\share\"#.into(),
                r#"a\\"b"#.into(),
                "tab\there".into(),
                "--bus=ws://127.0.0.1:7895/bus".into(),
            ],
        ];
        for args in cases {
            let line = windows_command_line(&args);
            assert_eq!(split_windows(&line), args, "{line}");
        }
        assert_eq!(windows_command_line(&["--local".into()]), "--local");
    }

    #[test]
    fn helper_plan_carries_every_value_and_the_script_carries_none() {
        let handoff = InstallerHelper {
            pid: 42,
            installer: r"C:\Users\o’neil\Temp\Workspacer-Native-Rust-Preview-Setup-1.2.3-x64.exe".into(),
            expected_version: "1.2.3".into(),
            exe: r"C:\Users\o’neil\AppData\Local\Programs\Workspacer Native Rust Preview\wks-native.exe"
                .into(),
            args: vec!["--local".into(), r#"it's "x""#.into()],
            cwd: r"C:\Users\o’neil".into(),
            state_dir: r"C:\Users\o’neil\AppData\Local\Workspacer Native Rust Preview\updates".into(),
            powershell: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into(),
            timeouts: Timeouts::default(),
            rollback: false,
        };
        let plan = handoff.plan("n1").unwrap();
        // Path splitting follows the build host; values are what was given.
        assert_eq!(plan["parentId"], 42);
        assert_eq!(plan["expected"], "1.2.3");
        assert_eq!(plan["arguments"], r#"--local "it's \"x\"""#);
        assert_eq!(plan["installer"], handoff.installer.to_str().unwrap());
        assert_eq!(plan["appExitMs"], 15 * 60 * 1000);
        assert!(
            plan["state"]
                .as_str()
                .unwrap()
                .ends_with("last-update.json")
        );
        // Nothing user-controlled is parsed as PowerShell, and the script
        // survives Windows command-line quoting unchanged.
        assert!(!HELPER_SCRIPT.contains('"'));
        assert!(HELPER_SCRIPT.contains("$env:WKS_UPDATE_PLAN"));
        assert!(HELPER_SCRIPT.contains("'/S /D=' + $plan.installDir"));
        let bad = InstallerHelper {
            expected_version: "latest".into(),
            ..handoff
        };
        assert!(bad.plan("n1").is_err(), "a non-version is never expected");
    }

    #[test]
    fn last_update_is_reported_once_and_a_stopped_helper_is_explained() {
        let dir = std::env::temp_dir().join(format!(
            "wks-update-outcome-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |state: &str, age: i64| {
            let time = chrono::Utc::now() - chrono::TimeDelta::seconds(age);
            std::fs::write(
                dir.join(STATE_FILE),
                json!({"state": state, "detail": "", "expected": "1.2.3", "time": time.to_rfc3339()})
                    .to_string(),
            )
            .unwrap();
        };
        assert!(take_outcome(&dir).is_none(), "nothing recorded");
        write("succeeded", 1);
        assert_eq!(take_outcome(&dir).unwrap()["state"], "succeeded");
        assert!(take_outcome(&dir).is_none(), "reported once");
        write("waiting", 5);
        assert!(
            take_outcome(&dir).is_none(),
            "a helper may still be waiting"
        );
        write("waiting", 600);
        assert!(
            take_outcome(&dir).is_none(),
            "a second app must not consume a live 15-minute wait"
        );
        write("waiting", 1200);
        let stopped = take_outcome(&dir).unwrap();
        assert_eq!(stopped["state"], "failed");
        assert!(
            stopped["detail"]
                .as_str()
                .unwrap()
                .contains("stopped while waiting")
        );
        write("installing", 120);
        assert!(take_outcome(&dir).is_none(), "the installer may still run");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_helper_checks_signatures_while_verifying_and_a_stuck_check_fails() {
        let verifying = HELPER_SCRIPT.find("Set-State 'verifying'").unwrap();
        let installing = HELPER_SCRIPT.find("Set-State 'installing'").unwrap();
        let checked = HELPER_SCRIPT.find("if (-not (Test-Signature))").unwrap();
        assert!(verifying < checked && checked < installing);
        assert!(HELPER_SCRIPT.contains("exit 9"));
        assert!(HELPER_SCRIPT.contains(
            "if ($current.Status -eq 'NotSigned') {\n        $script:signature = 'unsigned'"
        ));
        assert!(HELPER_SCRIPT.contains("$script:signature = 'invalid build'"));
        assert!(HELPER_SCRIPT.contains("if (-not ($sameSubject -and $sameIssuer)) {\n        $script:signature = 'other signer'"));
        // The issuer's organization, not the exact intermediate, must match.
        assert!(HELPER_SCRIPT.contains("$sameIssuer = $issuer -ne '' -and [string]::Equals($signerIssuer, $issuer, [StringComparison]::OrdinalIgnoreCase)"));
        assert!(
            HELPER_SCRIPT.contains("$issuer = Get-IssuerOrganization $current.SignerCertificate")
        );
        assert!(
            HELPER_SCRIPT
                .contains("$signerIssuer = Get-IssuerOrganization $offered.SignerCertificate")
        );
        assert!(HELPER_SCRIPT.contains("IssuerName.Format($true)"));
        assert!(!HELPER_SCRIPT.contains("SignerCertificate.Issuer\n"));
        assert!(!HELPER_SCRIPT.contains("[string]$current.SignerCertificate.Issuer"));
        assert!(HELPER_SCRIPT.contains("$script:signature = 'unsigned'"));
        assert!(HELPER_SCRIPT.contains("$offered.Status -ne 'Valid'"));

        let dir = std::env::temp_dir().join(format!(
            "wks-update-verify-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |age: i64| {
            let time = chrono::Utc::now() - chrono::TimeDelta::seconds(age);
            std::fs::write(
                dir.join(STATE_FILE),
                json!({"state": "verifying", "detail": "", "expected": "1.2.3", "time": time.to_rfc3339()})
                    .to_string(),
            )
            .unwrap();
        };
        write(30);
        assert!(take_outcome(&dir).is_none(), "within the grace");
        write(VERIFY_GRACE.as_secs() as i64 + 5);
        let stuck = take_outcome(&dir).unwrap();
        assert_eq!(stuck["state"], "failed");
        assert!(stuck["detail"].as_str().unwrap().contains("verifying"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn linux_release() -> Value {
        let base = "https://github.com/DJTouchette/workspacer/releases/download/v0.171.0";
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            _ => "x64",
        };
        let archive = format!("workspacer-0.171.0-linux-{arch}.tar.gz");
        let image = format!("Workspacer-0.171.0-linux-{arch}.AppImage");
        let dmg = format!("Workspacer-0.171.0-macos-{arch}.dmg");
        json!({
            "tag_name": "v0.171.0",
            "html_url": "https://github.com/DJTouchette/workspacer/releases/tag/v0.171.0",
            "assets": [
                {"name": archive, "size": 10, "digest": "sha256:".to_owned() + &"a".repeat(64),
                 "browser_download_url": format!("{base}/{archive}")},
                {"name": image, "size": 20,
                 "browser_download_url": format!("{base}/{image}")},
                {"name": format!("{image}.sha256"), "size": 90,
                 "browser_download_url": format!("{base}/{image}.sha256")},
                {"name": dmg, "size": 30,
                 "browser_download_url": format!("{base}/{dmg}")},
            ]
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn self_updating_installs_get_their_own_package_with_a_checksum() {
        use kind::InstallKind;
        let release = linux_release();
        let archive = InstallKind::Archive {
            target: "/home/u/.local/lib/workspacer-native".into(),
        };
        let result = check_result_with("0.170.1", &release, &archive, None);
        assert_eq!(result["installable"], true);
        assert_eq!(result["install"], "archive");
        assert!(
            result["asset"]["name"]
                .as_str()
                .unwrap()
                .ends_with(".tar.gz")
        );
        assert_eq!(result["asset"]["sha256"], "a".repeat(64));
        // An AppImage gets the AppImage, checked by its .sha256 file.
        let image = InstallKind::AppImage {
            target: "/home/u/Apps/Workspacer.AppImage".into(),
        };
        let result = check_result_with("0.170.1", &release, &image, None);
        assert_eq!(result["installable"], true);
        assert!(
            result["asset"]["name"]
                .as_str()
                .unwrap()
                .ends_with(".AppImage")
        );
        assert!(result["asset"]["sha256"].is_null());
        assert!(
            result["asset"]["sha256_url"]
                .as_str()
                .unwrap()
                .ends_with(".AppImage.sha256")
        );
        assert_eq!(result["latest"], "0.171.0");
        // A package manager's copy never installs itself and says how.
        let aur = InstallKind::PackageManager {
            hint: kind::AUR_HINT.into(),
        };
        let result = check_result_with("0.170.1", &release, &aur, None);
        assert_eq!(result["installable"], false);
        assert_eq!(result["update_available"], true);
        assert_eq!(result["package_hint"], "yay -Syu workspacer-bin");
        // A version rolled back here is not offered again.
        let result = check_result_with("0.170.1", &release, &archive, Some("0.171.0"));
        assert_eq!(result["update_available"], false);
        assert_eq!(result["skipped"], "0.171.0");
        let result = check_result_with("0.170.1", &release, &archive, Some("0.170.5"));
        assert_eq!(
            result["update_available"], true,
            "only that version is skipped"
        );
        assert!(result["skipped"].is_null());
    }

    #[test]
    fn a_package_without_a_checksum_is_refused() {
        let base = "https://github.com/DJTouchette/workspacer/releases/download/v1";
        let none = json!({"name": "x", "url": format!("{base}/x")});
        let error = required_checksum(&none).unwrap_err().to_string();
        assert!(error.contains("no SHA-256"), "{error}");
        let digest = json!({"sha256": "A".repeat(64)});
        assert_eq!(
            required_checksum(&digest).unwrap(),
            Checksum::Digest("a".repeat(64))
        );
        assert!(required_checksum(&json!({"sha256": "abc"})).is_err());
        let sidecar = json!({"sha256_url": format!("{base}/x.sha256")});
        assert_eq!(
            required_checksum(&sidecar).unwrap(),
            Checksum::Sidecar(format!("{base}/x.sha256"))
        );
        let elsewhere = json!({"sha256_url": "https://example.invalid/x.sha256"});
        assert!(required_checksum(&elsewhere).is_err());
        // With no checksum anywhere, the release check does not offer it.
        #[cfg(target_os = "linux")]
        {
            let mut release = linux_release();
            release["assets"]
                .as_array_mut()
                .unwrap()
                .retain(|a| !a["name"].as_str().unwrap().ends_with(".sha256"));
            let image = kind::InstallKind::AppImage {
                target: "/home/u/Workspacer.AppImage".into(),
            };
            let result = check_result_with("0.170.1", &release, &image, None);
            assert_eq!(result["installable"], false);
            assert!(
                result["manual_reason"]
                    .as_str()
                    .unwrap()
                    .contains("no checksum")
            );
        }
    }

    #[test]
    fn the_sidecar_is_capped_on_the_bytes_read_and_must_name_the_package() {
        let mut buffer = Vec::new();
        // However many chunks it arrives in, whatever Content-Length said.
        for _ in 0..4 {
            take_sidecar_chunk(&mut buffer, &[b'a'; 1024]).unwrap();
        }
        assert!(take_sidecar_chunk(&mut buffer, b"a").is_err());
        assert_eq!(buffer.len(), MAX_SIDECAR_BYTES);
        let digest = "b".repeat(64);
        let name = "Workspacer-0.171.0-linux-x64.AppImage";
        assert_eq!(
            parse_sidecar(&format!("{digest}  {name}\n"), name).unwrap(),
            digest
        );
        assert_eq!(
            parse_sidecar(&format!("{digest} *{name}"), name).unwrap(),
            digest
        );
        assert_eq!(parse_sidecar(&digest, name).unwrap(), digest);
        assert!(parse_sidecar(&format!("{digest}  other.AppImage"), name).is_err());
        assert!(parse_sidecar("not a checksum", name).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn downloads_go_into_new_private_folders_marked_while_preparing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "wks-update-downloads-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let preparing = Preparing::start(&dir).unwrap();
        let downloads = dir.join(DOWNLOADS);
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&downloads), 0o700);
        assert!(preparing_here());
        assert!(preparing_elsewhere(&downloads), "a live process marked it");
        let a = preparing.folder().unwrap();
        let b = preparing.folder().unwrap();
        assert_ne!(a, b);
        assert_eq!(mode(&a), 0o700);
        assert!(a.starts_with(&downloads));
        drop(preparing);
        assert!(!preparing_here());
        assert!(!downloads.join(PREPARING).exists());
        assert!(!preparing_elsewhere(&downloads));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn other_platforms_never_start_a_powershell_helper() {
        let handoff = InstallerHelper {
            pid: 1,
            installer: "/nonexistent/setup.exe".into(),
            expected_version: "1.2.3".into(),
            exe: "/nonexistent/wks-native".into(),
            args: vec![],
            cwd: "/".into(),
            state_dir: "/nonexistent/updates".into(),
            powershell: "/nonexistent/powershell".into(),
            timeouts: Timeouts::default(),
            rollback: false,
        };
        // Not installed by install.sh, as an AppImage or as a writable app:
        // nothing is armed and nothing is written.
        assert!(hand_off(&handoff).is_err());
        assert!(!std::path::Path::new("/nonexistent/updates").exists());
    }
}
