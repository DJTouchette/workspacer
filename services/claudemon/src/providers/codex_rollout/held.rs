//! Which rollout a Codex terminal is on: the one that it has open to write to.
//! Nothing in a rollout says so, and what it says, its folder and when its
//! thread began, is the same for two terminals that start together.

use std::path::{Path, PathBuf};

use super::{is_rollout, rollout_meta, Terminal};
use crate::session::SessionStore;

pub(super) struct Search {
    terminal: Option<u32>,
}

impl Search {
    pub(super) fn new(terminal: &Terminal) -> Self {
        Self {
            terminal: terminal.process,
        }
    }

    pub(super) fn pass(&mut self, _store: &SessionStore, _session_id: &str) -> Option<PathBuf> {
        let open = crate::session_load::written_in_terminal(self.terminal?);
        let rollouts = open.into_iter().filter(|path| is_rollout(path));
        // The newest: its user can have begun another thread already.
        rollouts
            .filter(|path| is_of_the_user(path))
            .max_by_key(|path| {
                std::fs::metadata(path)
                    .and_then(|file| file.modified())
                    .ok()
            })
    }
}

/// Whether the thread is not one of Codex's subagents, which run in the same
/// process.
fn is_of_the_user(rollout: &Path) -> bool {
    let (meta, _) = rollout_meta(rollout);
    meta.is_some_and(|meta| meta["source"]["subagent"].is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::codex_rollout::discover_rollout;
    use crate::session::conversation::tests::Scratch;
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    /// A process with a terminal session of its own, which does the lines it
    /// is given.
    struct Shell(Child);

    impl Shell {
        fn new() -> Self {
            use std::os::unix::process::CommandExt;
            let mut shell = Command::new("/bin/sh");
            shell.stdin(Stdio::piped()).stdout(Stdio::piped());
            // SAFETY: setsid may be called between fork and exec.
            unsafe {
                shell.pre_exec(|| match nix::libc::setsid() {
                    -1 => Err(std::io::Error::last_os_error()),
                    _ => Ok(()),
                });
            }
            Self(shell.spawn().unwrap())
        }

        fn does(&mut self, line: &str) {
            let input = self.0.stdin.as_mut().unwrap();
            writeln!(input, "{line}; echo").unwrap();
            let mut done = [0];
            let output = self.0.stdout.as_mut().unwrap();
            std::io::Read::read_exact(output, &mut done).unwrap();
        }

        fn terminal(&self) -> Terminal {
            Terminal {
                cwd: "/w".into(),
                process: Some(self.0.id()),
                resumes: false,
            }
        }
    }

    impl Drop for Shell {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn rollout(dir: &Path, name: &str, source: serde_json::Value) -> PathBuf {
        let path = dir
            .canonicalize()
            .unwrap()
            .join(format!("rollout-{name}.jsonl"));
        let meta = serde_json::json!({"cwd": "/w", "source": source});
        let row = serde_json::json!({"type": "session_meta", "payload": meta});
        std::fs::write(&path, format!("{row}\n")).unwrap();
        path
    }

    #[test]
    fn each_of_two_terminals_in_a_folder_has_the_rollout_that_it_writes() {
        let dir = Scratch::new();
        let (a, b) = (
            rollout(&dir.0, "a", "cli".into()),
            rollout(&dir.0, "b", "cli".into()),
        );
        let of_agent = serde_json::json!({"subagent": "review"});
        let agent = rollout(&dir.0, "agent", of_agent);
        let (mut first, mut second) = (Shell::new(), Shell::new());
        let store = SessionStore::new();
        let finds = |shell: &Shell| Search::new(&shell.terminal()).pass(&store, "s");
        // One that is only read, as in a list of what can be resumed, is not it.
        first.does(&format!("exec 3<'{}'", b.display()));
        assert_eq!(finds(&first), None);
        second.does(&format!(
            "exec 3>>'{}' 4>>'{}'",
            b.display(),
            agent.display()
        ));
        assert_eq!(finds(&first), None);
        first.does(&format!("exec 3>>'{}'", a.display()));
        assert_eq!((finds(&first), finds(&second)), (Some(a), Some(b)));
    }

    /// The first message may wait for an answer of the user's in the terminal.
    #[tokio::test(start_paused = true)]
    async fn a_rollout_is_found_however_late_the_first_message_is() {
        let dir = Scratch::new();
        let store = SessionStore::new();
        store.register_managed("late", "/w", "codex");
        let path = rollout(&dir.0, "late", "cli".into());
        let mut shell = Shell::new();
        let terminal = shell.terminal();
        let first_message = async {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            shell.does(&format!("exec 3>>'{}'", path.display()));
        };
        let found = discover_rollout(&store, "late", &terminal);
        assert_eq!(tokio::join!(found, first_message).0, Some(path.clone()));
    }
}
