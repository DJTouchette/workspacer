//! The loopback ports that agents' servers are started on.

use std::fs::{File, OpenOptions};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

/// A free loopback port, held until it is dropped: keep it until the server
/// listens. That takes a second or so, in which the port looks free to others.
/// Two servers started at once could be given the same one, and whoever
/// connected would talk to the one that got it: another session's agent.
pub(crate) struct Port {
    pub(crate) number: u16,
    /// Locked, so that no other engine on this machine picks the same one.
    held: Option<(File, PathBuf)>,
}

impl Port {
    pub(crate) fn pick() -> std::io::Result<Self> {
        // Any program that connects somewhere may be given one of the range
        // systems hand out (from 32768 or 49152), so it is one below that.
        let some = || 20_000 + (uuid::Uuid::new_v4().as_u128() % 12_000) as u16;
        Self::pick_of(std::iter::repeat_with(some).take(50), &std::env::temp_dir())
    }

    fn pick_of(ports: impl Iterator<Item = u16>, dir: &Path) -> std::io::Result<Self> {
        let bind = |port| TcpListener::bind(("127.0.0.1", port));
        for number in ports {
            let path = dir.join(format!("wks-port-{number}.lock"));
            let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) else {
                continue;
            };
            if file.try_lock().is_err() {
                continue;
            }
            let port = Self {
                number,
                held: Some((file, path)),
            };
            if bind(number).is_ok() {
                return Ok(port);
            }
        }
        let number = bind(0)?.local_addr()?.port();
        Ok(Self { number, held: None })
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        if let Some((_, path)) = &self.held {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_not_given_twice_while_its_server_starts() {
        let dir = tempfile::tempdir().unwrap();
        // Out of the way of what other tests are given.
        let is_free = |port: &u16| TcpListener::bind(("127.0.0.1", *port)).is_ok();
        let some = || 10_000 + (uuid::Uuid::new_v4().as_u128() % 10_000) as u16;
        let mut free: Vec<u16> = std::iter::repeat_with(some)
            .filter(is_free)
            .take(1)
            .collect();
        free.extend((free[0] + 1..).find(is_free));
        let pick = || Port::pick_of(free.iter().copied(), dir.path()).unwrap();
        let (first, second) = (pick(), pick());
        assert_eq!([first.number, second.number], free[..]);
        // None is left of those: one from the system, and not one of them.
        assert!(!free.contains(&pick().number));
        drop(first);
        assert_eq!(pick().number, free[0]);
        // One that listens is taken, held or not.
        let _server = TcpListener::bind(("127.0.0.1", free[0])).unwrap();
        assert!(!free.contains(&pick().number));
        drop(second);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
