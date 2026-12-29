//! The user's service manager: systemd on Linux, launchd on macOS. Both start
//! the service at login, again after a crash, and leave its agents running
//! when it ends: each is under a shim the next start picks up.
use anyhow::{Context as _, Result, bail};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

const UNIT: &str = "workspacer-hub.service";
const LABEL: &str = "dev.workspacer.hub";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Systemd,
    Launchd,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Up, on its way up, or waiting to be started again after a crash.
    Active,
    Stopped,
    /// It gave up.
    Failed,
}
#[derive(Clone, Debug)]
pub(super) struct Manager {
    kind: Kind,
    /// The unit or property list, whose presence is the opt-in.
    pub file: PathBuf,
}
/// What the file is written from.
pub(super) struct Definition<'a> {
    /// The program and what goes before `service run`.
    pub program: &'a [PathBuf],
    pub data: &'a Path,
}
impl Definition<'_> {
    fn command(&self) -> Result<Vec<&str>> {
        self.program
            .iter()
            .map(PathBuf::as_path)
            .chain(["service", "run", "--data"].map(Path::new))
            .chain([self.data])
            .map(|part| {
                part.to_str()
                    .filter(|part| !part.contains(['\n', '\r']))
                    .with_context(|| format!("a service cannot name {}", part.display()))
            })
            .collect()
    }
}

/// A word of `ExecStart=`, taken as it is: the program, where systemd puts in
/// no variables.
fn systemd_program(word: &str) -> String {
    let escaped = word
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}
/// And an argument, where it does.
fn systemd_quote(argument: &str) -> String {
    systemd_program(&argument.replace('$', "$$"))
}
fn xml_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn capture(command: &mut Command) -> Result<std::process::Output> {
    let name = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("cannot run {name}"))
}
fn run(command: &mut Command) -> Result<()> {
    let output = capture(command)?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    bail!(
        "{} failed: {}",
        command.get_program().to_string_lossy(),
        said.trim()
    )
}
fn systemctl(arguments: &[&str]) -> Command {
    let mut command = Command::new("systemctl");
    command.arg("--user").args(arguments);
    command
}
fn launchctl(arguments: &[&str]) -> Command {
    let mut command = Command::new("launchctl");
    command.args(arguments);
    command
}
/// The launchd domain of the user's desktop session.
fn domain() -> String {
    #[cfg(unix)]
    // SAFETY: getuid takes nothing and cannot fail.
    let user = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let user = 0;
    format!("gui/{user}")
}
fn job() -> String {
    format!("{}/{LABEL}", domain())
}

impl Manager {
    /// `None` where no service manager is supported.
    pub fn current() -> Option<Self> {
        let base = directories::BaseDirs::new()?;
        if cfg!(target_os = "linux") {
            Some(Self {
                kind: Kind::Systemd,
                file: base.config_dir().join("systemd/user").join(UNIT),
            })
        } else if cfg!(target_os = "macos") {
            Some(Self {
                kind: Kind::Launchd,
                file: base
                    .home_dir()
                    .join("Library/LaunchAgents")
                    .join(format!("{LABEL}.plist")),
            })
        } else {
            None
        }
    }
    pub fn name(&self) -> &'static str {
        match self.kind {
            Kind::Systemd => "systemd",
            Kind::Launchd => "launchd",
        }
    }
    /// Whether the service is set up for the app whose data is in `data`.
    pub fn installed(&self, data: &Path) -> bool {
        let named = data.to_str().map(|data| match self.kind {
            Kind::Systemd => systemd_quote(data),
            Kind::Launchd => format!("<string>{}</string>", xml_text(data)),
        });
        match (std::fs::read_to_string(&self.file), named) {
            (Ok(text), Some(named)) => text.contains(&named),
            _ => false,
        }
    }
    fn render(&self, definition: &Definition) -> Result<String> {
        let command = definition.command()?;
        Ok(match self.kind {
            Kind::Systemd => {
                let command: Vec<_> = [systemd_program(command[0])]
                    .into_iter()
                    .chain(command[1..].iter().map(|word| systemd_quote(word)))
                    .collect();
                format!(
                    "\
# Written by `workspacer service install`; `workspacer service remove` deletes it.
# Change it with `systemctl --user edit {UNIT}`.
[Unit]
Description=Workspacer hub
# Give up on a hub that cannot start, so its reason is seen.
StartLimitIntervalSec=60
StartLimitBurst=4

[Service]
Type=exec
ExecStart={}
Restart=on-failure
RestartSec=2
TimeoutStopSec=60
# Agents outlive a crash of the hub, which picks them up when it is back. The
# default would end them with it, and one agent out of memory would end all.
KillMode=process
OOMPolicy=continue

[Install]
WantedBy=default.target
",
                    command.join(" ")
                )
            }
            Kind::Launchd => {
                let command: String = command
                    .into_iter()
                    .map(|part| format!("    <string>{}</string>\n", xml_text(part)))
                    .collect();
                let log = self.log(definition.data);
                let log = xml_text(log.to_str().context("the data folder's name is not text")?);
                format!(
                    "\
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<!-- Written by `workspacer service install`; `workspacer service remove` deletes it. -->
<plist version=\"1.0\">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
{command}  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>AbandonProcessGroup</key><true/>
  <key>ExitTimeOut</key><integer>60</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"
                )
            }
        })
    }
    /// launchd keeps no journal.
    fn log(&self, data: &Path) -> PathBuf {
        data.join("logs/service.log")
    }
    /// Write the definition and have the service start at every login. It is
    /// not started now. A failure leaves the definition as it was: the file is
    /// the opt-in, and the app would go by one that does not work.
    pub fn install(&self, definition: &Definition) -> Result<()> {
        let before = std::fs::read(&self.file).ok();
        let written = self.write(definition);
        if written.is_err() {
            let _ = match before {
                Some(before) => crate::services::platform::atomic_bytes(&self.file, &before, false),
                None => std::fs::remove_file(&self.file).map_err(Into::into),
            };
            self.reload();
        }
        written
    }
    fn reload(&self) {
        if self.kind == Kind::Systemd {
            let _ = capture(&mut systemctl(&["daemon-reload"]));
        }
    }
    fn write(&self, definition: &Definition) -> Result<()> {
        let text = self.render(definition)?;
        let folder = self.file.parent().expect("a file in a folder");
        std::fs::create_dir_all(folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
        match self.kind {
            Kind::Systemd => {
                run(&mut systemctl(&["daemon-reload"]))
                    .context("this user has no systemd manager to run a service in")?;
                crate::services::platform::atomic_bytes(&self.file, text.as_bytes(), false)?;
                run(&mut systemctl(&["daemon-reload"]))?;
                run(&mut systemctl(&["enable", UNIT]))
            }
            Kind::Launchd => {
                std::fs::create_dir_all(definition.data.join("logs"))?;
                // It reads the file when it loads the job.
                let _ = capture(&mut launchctl(&["bootout", &job()]));
                // It may have been turned off, in Login Items for one.
                let _ = capture(&mut launchctl(&["enable", &job()]));
                crate::services::platform::atomic_bytes(&self.file, text.as_bytes(), false)
            }
        }
    }
    pub fn start(&self) -> Result<()> {
        match self.kind {
            Kind::Systemd => {
                // It refuses one that failed too often a moment ago.
                let _ = capture(&mut systemctl(&["reset-failed", UNIT]));
                run(&mut systemctl(&["start", UNIT]))
            }
            Kind::Launchd => {
                if capture(&mut launchctl(&["print", &job()]))?
                    .status
                    .success()
                {
                    return run(&mut launchctl(&["kickstart", &job()]));
                }
                let mut load = launchctl(&["bootstrap", &domain()]);
                run(load.arg(&self.file))
            }
        }
    }
    /// End it, and any start it is waiting to try again.
    pub fn stop(&self) -> Result<()> {
        match self.kind {
            Kind::Systemd => run(&mut systemctl(&["stop", UNIT])),
            // Fails when it is not loaded, and so already stopped.
            Kind::Launchd => capture(&mut launchctl(&["bootout", &job()])).map(drop),
        }
    }
    /// Take it away. It is stopped already. The file goes even where the
    /// service manager cannot be reached: the app goes by it.
    pub fn remove(&self) -> Result<()> {
        if self.kind == Kind::Systemd && run(&mut systemctl(&["disable", UNIT])).is_err() {
            let link = self.file.with_file_name("default.target.wants").join(UNIT);
            let _ = std::fs::remove_file(link);
        }
        std::fs::remove_file(&self.file)
            .with_context(|| format!("cannot delete {}", self.file.display()))?;
        self.reload();
        Ok(())
    }
    pub fn state(&self) -> Result<State> {
        let said = match self.kind {
            Kind::Systemd => {
                let mut ask = systemctl(&["show", "-p", "ActiveState", UNIT]);
                let said = capture(&mut ask)?;
                if !said.status.success() {
                    let why = String::from_utf8_lossy(&said.stderr);
                    bail!("systemctl failed: {}", why.trim());
                }
                said
            }
            Kind::Launchd => capture(&mut launchctl(&["print", &job()]))?,
        };
        Ok(self.read_state(&String::from_utf8_lossy(&said.stdout)))
    }
    fn read_state(&self, said: &str) -> State {
        let has = |line: &str| said.lines().any(|said| said.trim() == line);
        match self.kind {
            Kind::Systemd if has("ActiveState=failed") => State::Failed,
            Kind::Systemd if has("ActiveState=inactive") => State::Stopped,
            Kind::Launchd if has("state = running") => State::Active,
            // Told to restart: it does, ten seconds after the last start.
            Kind::Launchd
                if said.lines().any(|line| {
                    line.trim()
                        .strip_prefix("last exit code = ")
                        .and_then(|code| code.split(':').next())
                        == Some(&super::AGAIN.to_string())
                }) =>
            {
                State::Active
            }
            // It tries again for ever, ten seconds apart.
            Kind::Launchd
                if said.lines().any(|line| {
                    line.trim()
                        .strip_prefix("last exit code = ")
                        .is_some_and(|code| !code.starts_with(['0', '(']))
                }) =>
            {
                State::Failed
            }
            Kind::Launchd => State::Stopped,
            Kind::Systemd => State::Active,
        }
    }
    /// The last thing the service said about why it ended.
    pub fn last_error(&self, data: &Path) -> Option<String> {
        let said = match self.kind {
            Kind::Systemd => {
                let mut journal = Command::new("journalctl");
                journal.args(["--user", "-q", "-u", UNIT, "-n", "40", "-o", "cat"]);
                String::from_utf8_lossy(&capture(&mut journal).ok()?.stdout).into_owned()
            }
            Kind::Launchd => std::fs::read_to_string(self.log(data)).ok()?,
        };
        said.lines()
            .rev()
            .find_map(|line| line.strip_prefix("workspacer: "))
            .map(str::to_owned)
    }
    /// How to read everything it said.
    pub fn log_hint(&self, data: &Path) -> String {
        match self.kind {
            Kind::Systemd => format!("journalctl --user -u {UNIT}"),
            Kind::Launchd => self.log(data).display().to_string(),
        }
    }
    /// The command that keeps the service up with nobody logged in, when it
    /// is not kept up already.
    pub fn linger_hint(&self) -> Option<&'static str> {
        if self.kind != Kind::Systemd {
            return None;
        }
        let user = domain();
        let user = user.trim_start_matches("gui/");
        let mut ask = Command::new("loginctl");
        ask.args(["show-user", user, "-p", "Linger"]);
        let said = capture(&mut ask).ok()?;
        (String::from_utf8_lossy(&said.stdout).trim() == "Linger=no")
            .then_some("loginctl enable-linger")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(kind: Kind, directory: &Path) -> Manager {
        Manager {
            kind,
            file: directory.join("definition"),
        }
    }
    #[test]
    fn a_definition_names_the_program_and_folder_exactly() {
        let root = tempfile::tempdir().unwrap();
        let data = Path::new("/home/a \"b\" $HOME/100% <new>/Workspacer Native");
        let program = [
            PathBuf::from("/opt/My Apps/W.AppImage"),
            "workspacer".into(),
        ];
        let definition = Definition {
            program: &program,
            data,
        };
        let systemd = manager(Kind::Systemd, root.path());
        let unit = systemd.render(&definition).unwrap();
        assert!(unit.contains(
            r#"ExecStart="/opt/My Apps/W.AppImage" "workspacer" "service" "run" "--data" "/home/a \"b\" $$HOME/100%% <new>/Workspacer Native""#
        ), "{unit}");
        let launchd = manager(Kind::Launchd, root.path());
        let list = launchd.render(&definition).unwrap();
        assert!(
            list.contains("100% &lt;new&gt;/Workspacer Native</string>"),
            "{list}"
        );
        for (manager, text) in [(systemd, unit), (launchd, list)] {
            assert!(!manager.installed(data), "nothing is written yet");
            std::fs::write(&manager.file, text).unwrap();
            assert!(manager.installed(data));
            assert!(!manager.installed(Path::new("/home/a")), "another folder's");
            std::fs::remove_file(&manager.file).unwrap();
        }
        let broken = Definition {
            program: &program,
            data: Path::new("/a\nExecStart=/bin/false"),
        };
        assert!(manager(Kind::Systemd, root.path()).render(&broken).is_err());
    }
    #[test]
    fn what_a_manager_says_is_read_as_a_state() {
        let systemd = manager(Kind::Systemd, Path::new("/"));
        for (said, state) in [
            ("ActiveState=active\n", State::Active),
            ("ActiveState=activating\n", State::Active),
            ("ActiveState=inactive\n", State::Stopped),
            ("ActiveState=failed\n", State::Failed),
        ] {
            assert_eq!(systemd.read_state(said), state);
        }
        let launchd = manager(Kind::Launchd, Path::new("/"));
        for (said, state) in [
            ("\tstate = running\n\tlast exit code = 1\n", State::Active),
            (
                "\tstate = not running\n\tlast exit code = 1\n",
                State::Failed,
            ),
            (
                "\tstate = not running\n\tlast exit code = 75: EX_TEMPFAIL\n",
                State::Active,
            ),
            (
                "\tstate = not running\n\tlast exit code = 78: EX_CONFIG\n",
                State::Failed,
            ),
            (
                "\tstate = not running\n\tlast exit code = 0\n",
                State::Stopped,
            ),
            (
                "\tstate = spawn scheduled\n\tlast exit code = (never exited)\n",
                State::Stopped,
            ),
            ("", State::Stopped),
        ] {
            assert_eq!(launchd.read_state(said), state, "{said}");
        }
    }
}
