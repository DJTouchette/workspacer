//! How this copy was installed, which decides whether it may replace itself.
//!
//! Only three layouts update in place on macOS and Linux: the folder
//! `install.sh` wrote (`<prefix>/lib/workspacer-native`, recognised by its
//! `installed-files` record), an AppImage this process really runs from, and
//! a `.app` bundle in a folder this user can write. A package manager's copy
//! is left to the package manager; anything else is updated by hand.
use std::path::{Path, PathBuf};

/// Where the AUR package installs, for the update hint when `pacman` cannot
/// be asked.
const AUR_LIB: &str = "/usr/lib/workspacer-native";
pub const AUR_HINT: &str = "yay -Syu workspacer-bin";
pub const PACKAGE_HINT: &str = "Update Workspacer with the package manager that installed it.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// The per-user Windows installer, run by `update_helper.ps1`.
    WindowsInstaller,
    /// `install.sh` from the Linux archive. `target` is
    /// `<prefix>/lib/workspacer-native`, the folder an update replaces.
    Archive { target: PathBuf },
    /// A Linux AppImage. `target` is the `.AppImage` file itself.
    AppImage { target: PathBuf },
    /// A macOS app bundle in a folder this user can write.
    MacApp { target: PathBuf },
    /// Installed (and updated) by a package manager; `hint` says how.
    PackageManager { hint: String },
    /// The app cannot replace itself; `reason` says why.
    Manual { reason: String },
}

impl InstallKind {
    /// The name the About card and the release check use.
    pub fn label(&self) -> &'static str {
        match self {
            Self::WindowsInstaller => "windows-installer",
            Self::Archive { .. } => "archive",
            Self::AppImage { .. } => "appimage",
            Self::MacApp { .. } => "app",
            Self::PackageManager { .. } => "package-manager",
            Self::Manual { .. } => "manual",
        }
    }

    /// The file or folder an in-place update replaces.
    pub fn target(&self) -> Option<&Path> {
        match self {
            Self::Archive { target } | Self::AppImage { target } | Self::MacApp { target } => {
                Some(target)
            }
            _ => None,
        }
    }

    /// Whether the replaced thing is one file (an AppImage) or a folder.
    pub fn is_file(&self) -> bool {
        matches!(self, Self::AppImage { .. })
    }

    /// The executable that starts the copy installed at `target`.
    pub fn launcher(&self, target: &Path) -> PathBuf {
        launcher(self.label(), target)
    }
}

/// The executable that starts a copy of kind `label` installed at `target`.
pub fn launcher(label: &str, target: &Path) -> PathBuf {
    match label {
        "appimage" => target.to_path_buf(),
        "app" => target.join("Contents/MacOS/wks-native"),
        _ => target.join("wks-native"),
    }
}

/// The build stamp of a copy installed at `target`, where it has one that
/// can be read without running it (an AppImage's is inside its image).
pub fn stamp(target: &Path) -> Option<PathBuf> {
    [
        target.join("build-stamp.json"),
        target.join("Contents/Resources/build-stamp.json"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// The version a copy at `target` reports in its build stamp.
pub fn stamped_version(target: &Path) -> Option<String> {
    let value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(stamp(target)?).ok()?).ok()?;
    value["version"].as_str().map(str::to_owned)
}

/// What detection looks at; tests build their own.
#[derive(Clone, Debug)]
pub struct Probe {
    /// `current_exe()`.
    pub exe: PathBuf,
    /// `$APPIMAGE` and `$APPDIR`, which the AppImage runtime sets and which
    /// every process started from an AppImage inherits.
    pub appimage: Option<PathBuf>,
    pub appdir: Option<PathBuf>,
    /// `std::env::consts::OS`.
    pub os: &'static str,
}

impl Probe {
    pub fn current() -> std::io::Result<Self> {
        let var = |name| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Ok(Self {
            exe: std::env::current_exe()?,
            appimage: var("APPIMAGE"),
            appdir: var("APPDIR"),
            os: std::env::consts::OS,
        })
    }
}

/// A package that owns a file, as `pacman -Qo` or `dpkg -S` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub manager: &'static str,
    pub package: String,
}

/// How this process was installed (computed once).
pub fn current() -> InstallKind {
    static KIND: std::sync::OnceLock<InstallKind> = std::sync::OnceLock::new();
    KIND.get_or_init(|| match Probe::current() {
        Ok(probe) => detect(&probe, &package_owner),
        Err(error) => InstallKind::Manual {
            reason: format!("Workspacer could not find its own executable: {error}"),
        },
    })
    .clone()
}

pub fn detect(probe: &Probe, owner: &dyn Fn(&Path) -> Option<Owner>) -> InstallKind {
    if probe.os == "windows" {
        return InstallKind::WindowsInstaller;
    }
    let exe = std::fs::canonicalize(&probe.exe).unwrap_or_else(|_| probe.exe.clone());
    if probe.os == "linux"
        && let Some(image) = appimage(probe, &exe)
    {
        return writable_or_manual(InstallKind::AppImage { target: image });
    }
    if under_system_usr(&exe) {
        return InstallKind::PackageManager {
            hint: hint(owner(&exe), &exe),
        };
    }
    if probe.os == "linux"
        && let Some(target) = archive_target(&exe)
    {
        return writable_or_manual(InstallKind::Archive { target });
    }
    if probe.os == "macos"
        && let Some(bundle) = app_bundle(&exe)
    {
        if bundle.to_string_lossy().contains("/AppTranslocation/") {
            return InstallKind::Manual {
                reason: "macOS is running Workspacer from a temporary copy. Move Workspacer.app to Applications, open it from there, and update again.".into(),
            };
        }
        return writable_or_manual(InstallKind::MacApp { target: bundle });
    }
    if let Some(found) = owner(&exe) {
        return InstallKind::PackageManager {
            hint: hint(Some(found), &exe),
        };
    }
    InstallKind::Manual {
        reason: if probe.os == "linux" {
            "This copy was not installed by install.sh or run as an AppImage, so it cannot replace itself. Run install.sh from the new archive, or update it the way you installed it.".into()
        } else {
            "This copy cannot replace itself. Install the new version the way you installed this one.".into()
        },
    }
}

/// `$APPIMAGE`, but only when this process really runs from that image:
/// the executable is inside `$APPDIR` (the image's mount) and the image is
/// one of ours. Another AppImage that started this app passes both
/// variables on, and its image must never be replaced.
fn appimage(probe: &Probe, exe: &Path) -> Option<PathBuf> {
    let appdir = std::fs::canonicalize(probe.appdir.as_ref()?).ok()?;
    if !exe.starts_with(&appdir) {
        return None;
    }
    let image = std::fs::canonicalize(probe.appimage.as_ref()?).ok()?;
    let name = image.file_name()?.to_str()?.to_ascii_lowercase();
    if !(name.starts_with("workspacer") && name.ends_with(".appimage")) {
        return None;
    }
    std::fs::metadata(&image)
        .ok()
        .filter(|m| m.is_file())
        .map(|_| image)
}

/// `/usr` belongs to the system's packages; `/usr/local` is the admin's.
fn under_system_usr(exe: &Path) -> bool {
    exe.starts_with("/usr") && !exe.starts_with("/usr/local")
}

/// `<prefix>/lib/workspacer-native` when `install.sh` put this executable
/// there: its `installed-files` record lists it.
fn archive_target(exe: &Path) -> Option<PathBuf> {
    let lib = exe.parent()?;
    if lib.file_name()? != "workspacer-native" || lib.parent()?.file_name()? != "lib" {
        return None;
    }
    let record = std::fs::read_to_string(lib.join("installed-files")).ok()?;
    record
        .lines()
        .filter(|line| line.ends_with("/wks-native"))
        .any(|line| std::fs::canonicalize(line).is_ok_and(|path| path == exe))
        .then(|| lib.to_path_buf())
}

/// `…/Name.app` for `…/Name.app/Contents/MacOS/<exe>`.
fn app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then(|| bundle.to_path_buf())
}

fn hint(owner: Option<Owner>, exe: &Path) -> String {
    match owner {
        Some(owner) if owner.manager == "pacman" && owner.package == "workspacer-bin" => {
            AUR_HINT.into()
        }
        None if exe.starts_with(AUR_LIB) && Path::new("/usr/bin/pacman").exists() => {
            AUR_HINT.into()
        }
        _ => PACKAGE_HINT.into(),
    }
}

/// An install this user cannot change everywhere is updated by hand, with
/// the folder that stands in the way named.
fn writable_or_manual(kind: InstallKind) -> InstallKind {
    let Some(target) = kind.target() else {
        return kind;
    };
    match tree_writable(target) {
        Ok(()) => kind,
        Err(blocked) => InstallKind::Manual {
            reason: format!(
                "Workspacer is installed in {}, which this user cannot change ({} is not writable). Update it the way it was installed (for example, run install.sh again with the same permissions).",
                target.display(),
                blocked.display()
            ),
        },
    }
}

/// Every folder an update renames or replaces must be writable: the folder
/// holding `target` (its siblings are created there), `target` itself, and
/// every folder inside it (they are deleted once a kept copy expires).
/// Symbolic links are not followed. `Err` names the first one that is not.
pub fn tree_writable(target: &Path) -> Result<(), PathBuf> {
    let parent = target.parent().ok_or_else(|| target.to_path_buf())?;
    if !writable(parent) {
        return Err(parent.to_path_buf());
    }
    if !writable(target) {
        return Err(target.to_path_buf());
    }
    let mut pending = vec![target.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else {
            return Err(dir);
        };
        if !meta.is_dir() {
            continue;
        }
        if !writable(&dir) {
            return Err(dir);
        }
        let entries = std::fs::read_dir(&dir).map_err(|_| dir.clone())?;
        for entry in entries {
            let entry = entry.map_err(|_| dir.clone())?;
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid NUL-terminated path; access only reads it.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.permissions().readonly())
}

/// Which package, if any, owns `path`: `pacman -Qqo` on Arch-based systems,
/// `dpkg -S` on Debian-based ones. Only a `workspacer…` package counts.
pub fn package_owner(path: &Path) -> Option<Owner> {
    let queries: [(&'static str, &str, &[&str]); 2] = [
        ("pacman", "/usr/bin/pacman", &["-Qqo"]),
        ("dpkg", "/usr/bin/dpkg", &["-S"]),
    ];
    for (manager, program, args) in queries {
        if !Path::new(program).exists() {
            continue;
        }
        let Ok(output) = std::process::Command::new(program)
            .args(args)
            .arg(path)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        // pacman: "workspacer-bin"; dpkg: "workspacer:amd64: /usr/…".
        let text = String::from_utf8_lossy(&output.stdout);
        let package = text
            .lines()
            .next()
            .and_then(|line| line.split([':', ' ']).next())
            .unwrap_or_default()
            .trim();
        if package.to_ascii_lowercase().starts_with("workspacer") {
            return Some(Owner {
                manager,
                package: package.to_owned(),
            });
        }
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-kind-{name}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn nobody(_: &Path) -> Option<Owner> {
        None
    }

    fn is_root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    /// An `install.sh` layout under `prefix`, with its record.
    fn archive(prefix: &Path) -> PathBuf {
        let lib = prefix.join("lib/workspacer-native");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("wks-native"), "bin").unwrap();
        std::fs::write(
            lib.join("installed-files"),
            format!(
                "{}\n{}\n",
                lib.join("wks-native").display(),
                lib.join("build-stamp.json").display()
            ),
        )
        .unwrap();
        lib
    }

    /// An AppImage at `image` and a fake mount holding its executable.
    fn mounted(root: &Path, image_name: &str) -> (PathBuf, PathBuf, PathBuf) {
        std::fs::create_dir_all(root).unwrap();
        let image = root.join(image_name);
        std::fs::write(&image, "\x7fELF").unwrap();
        let mount = root.join(".mount_Worksp");
        let exe = mount.join("usr/lib/workspacer-native/wks-native");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "bin").unwrap();
        (image, mount, exe)
    }

    #[test]
    fn an_appimage_counts_only_when_this_process_runs_inside_its_mount() {
        let root = scratch("appimage");
        let (image, mount, exe) = mounted(&root, "Workspacer-0.170.1-linux-x64.AppImage");
        let probe = Probe {
            exe: exe.clone(),
            appimage: Some(image.clone()),
            appdir: Some(mount.clone()),
            os: "linux",
        };
        assert_eq!(
            detect(&probe, &nobody),
            InstallKind::AppImage {
                target: image.clone()
            }
        );

        // An archive install started by another AppImage inherits both
        // variables; its own install is what counts.
        let lib = archive(&root.join("prefix"));
        let inherited = Probe {
            exe: lib.join("wks-native"),
            ..probe.clone()
        };
        assert_eq!(
            detect(&inherited, &nobody),
            InstallKind::Archive {
                target: lib.clone()
            }
        );

        // $APPDIR names a different mount than the one this runs from.
        let other_mount = root.join(".mount_Other");
        std::fs::create_dir_all(&other_mount).unwrap();
        let mismatch = Probe {
            appdir: Some(other_mount),
            ..probe.clone()
        };
        assert!(matches!(
            detect(&mismatch, &nobody),
            InstallKind::Manual { .. }
        ));

        // Another program's image is never ours to replace.
        let (foreign, foreign_mount, foreign_exe) =
            mounted(&root.join("x"), "Krita-5.2-x86_64.AppImage");
        let other_app = Probe {
            exe: foreign_exe,
            appimage: Some(foreign),
            appdir: Some(foreign_mount),
            os: "linux",
        };
        assert!(matches!(
            detect(&other_app, &nobody),
            InstallKind::Manual { .. }
        ));

        // Case does not matter in the name.
        let (lower, lower_mount, lower_exe) = mounted(&root.join("y"), "workspacer.APPIMAGE");
        let lower_probe = Probe {
            exe: lower_exe,
            appimage: Some(lower.clone()),
            appdir: Some(lower_mount),
            os: "linux",
        };
        assert_eq!(
            detect(&lower_probe, &nobody),
            InstallKind::AppImage { target: lower }
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn archives_need_their_record_and_system_folders_belong_to_packages() {
        let root = scratch("archive");
        let lib = archive(&root.join("home/.local"));
        let probe = |exe: PathBuf| Probe {
            exe,
            appimage: None,
            appdir: None,
            os: "linux",
        };
        assert_eq!(
            detect(&probe(lib.join("wks-native")), &nobody),
            InstallKind::Archive {
                target: lib.clone()
            }
        );
        // Unpacked but never installed: no record.
        let unpacked = root.join("workspacer-0.170.1-linux-x64/lib/workspacer-native");
        std::fs::create_dir_all(&unpacked).unwrap();
        std::fs::write(unpacked.join("wks-native"), "bin").unwrap();
        assert!(matches!(
            detect(&probe(unpacked.join("wks-native")), &nobody),
            InstallKind::Manual { .. }
        ));
        // A package's file elsewhere is the package manager's.
        let owned = |_: &Path| {
            Some(Owner {
                manager: "dpkg",
                package: "workspacer".into(),
            })
        };
        assert_eq!(
            detect(&probe(unpacked.join("wks-native")), &owned),
            InstallKind::PackageManager {
                hint: PACKAGE_HINT.into()
            }
        );
        let aur = |_: &Path| {
            Some(Owner {
                manager: "pacman",
                package: "workspacer-bin".into(),
            })
        };
        assert_eq!(
            detect(&probe("/usr/lib/workspacer-native/wks-native".into()), &aur),
            InstallKind::PackageManager {
                hint: AUR_HINT.into()
            }
        );
        assert!(under_system_usr(Path::new("/usr/bin/wks-native")));
        assert!(!under_system_usr(Path::new(
            "/usr/local/lib/workspacer-native/wks-native"
        )));
        assert!(!under_system_usr(Path::new("/usrx/wks-native")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_tree_this_user_cannot_write_is_updated_by_hand() {
        if is_root() {
            eprintln!("skipped: root can write anything");
            return;
        }
        let root = scratch("readonly");
        let lib = archive(&root.join("prefix"));
        let nested = lib.join("share");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(tree_writable(&lib), Ok(()));
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(tree_writable(&lib), Err(nested.clone()));
        let probe = Probe {
            exe: lib.join("wks-native"),
            appimage: None,
            appdir: None,
            os: "linux",
        };
        match detect(&probe, &nobody) {
            InstallKind::Manual { reason } => {
                assert!(reason.contains("not writable"), "{reason}");
                assert!(reason.contains(&nested.display().to_string()), "{reason}");
            }
            other => panic!("expected manual, got {other:?}"),
        }
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The folder holding the install must be writable too.
        let lib_parent = lib.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&lib_parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(tree_writable(&lib), Err(lib_parent.clone()));
        std::fs::set_permissions(&lib_parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn macos_bundles_are_found_from_their_executable() {
        assert_eq!(
            app_bundle(Path::new(
                "/Applications/Workspacer.app/Contents/MacOS/wks-native"
            )),
            Some(PathBuf::from("/Applications/Workspacer.app"))
        );
        assert_eq!(app_bundle(Path::new("/opt/workspacer/wks-native")), None);
        assert_eq!(
            launcher("app", Path::new("/Applications/Workspacer.app")),
            PathBuf::from("/Applications/Workspacer.app/Contents/MacOS/wks-native")
        );
        assert_eq!(
            launcher("appimage", Path::new("/home/u/Workspacer.AppImage")),
            PathBuf::from("/home/u/Workspacer.AppImage")
        );
    }
}
