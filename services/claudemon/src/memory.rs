//! Giving freed memory back to the system, for the programs that embed the
//! engine on the system allocator (the native app and both hub binaries; the
//! standalone `claudemon` runs on mimalloc and needs none of this).
//!
//! On Linux, glibc keeps what a thread freed in that thread's arena, up to
//! eight arenas a core, and gives an arena's middle back only when asked to
//! (`malloc_trim`). An ended chat's log, or a large transcript read once,
//! then stays resident for good. So those programs start the trimming thread
//! with [`keep_trimmed`], and the engine says [`release_soon`] after freeing
//! something large.
//!
//! `malloc_trim` leaves one part alone: what is free at the end of a thread's
//! arena. glibc gives that back itself, as the last block before it is freed,
//! but only if it is more than a threshold, which it raises to as much as
//! 64 MB once a large block has been freed. Every arena could then keep that
//! much for good, so [`keep_trimmed`] also fixes the threshold.
//!
//! A trim holds each arena's lock while it walks it, so a thread that needs
//! that arena waits, the window's included. So it runs on a thread of its own,
//! a while after the last request, and rests in proportion to how long it took.
//!
//! Do not limit the number of arenas (`M_ARENA_MAX`) as well: with two, many
//! agents streaming at once took about 60% more processor time, for no less
//! memory once trimmed, and a trim held up the window for longer.
//!
//! Everything here does nothing on macOS, Windows and musl.

use std::time::Duration;

/// From a request to its trim: what is being let go is let go by then, and
/// chats that end together are one trim.
const SETTLE: Duration = Duration::from_secs(2);
/// The least time between two trims, and the least as a multiple of what the
/// last one took.
const REST: Duration = Duration::from_secs(20);
/// A read of a transcript at least this long is worth a trim after.
pub(crate) const LARGE_READ: u64 = 1024 * 1024;
const REST_PER_TRIM: u32 = 200;
/// How often the process is looked at for having gone idle.
const IDLE_LOOK: Duration = Duration::from_secs(60);
/// Idle is less processor time than this in [`IDLE_LOOK`]...
const IDLE_CPU: Duration = Duration::from_millis(1200);
/// ...and worth a trim after this much of it since the last one.
const WORKED_CPU: Duration = Duration::from_secs(5);

/// What an arena may keep free at its end. Setting it also stops glibc from
/// raising it, and from raising the size (128 KB) from which a block is mapped
/// on its own and so goes back as soon as it is freed.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const KEPT_PER_ARENA: libc::c_int = 1024 * 1024;

/// Give freed memory back from now on: limit what each arena keeps, and start
/// the thread that trims. Once per process, first thing in `main`; only a
/// program that runs on the system allocator should.
pub fn keep_trimmed() {
    // SAFETY: may be called from any thread at any time.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if unsafe { libc::mallopt(libc::M_TRIM_THRESHOLD, KEPT_PER_ARENA) } != 1 {
        tracing::warn!("could not limit the freed memory each arena keeps");
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    trimmer::start();
}

/// Something large was freed, or is about to be: trim before long. Cheap,
/// and nothing without [`keep_trimmed`].
pub fn release_soon() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    trimmer::request();
}

/// How long to leave the allocator alone after a trim that took `took`.
#[cfg_attr(not(all(target_os = "linux", target_env = "gnu")), allow(dead_code))]
fn rest_after(took: Duration) -> Duration {
    REST.max(took * REST_PER_TRIM)
}

/// Whether a process that used `lately` of processor time in the last
/// [`IDLE_LOOK`], and `since_trim` since the last trim, has gone idle after
/// work that may have left memory behind.
#[cfg_attr(not(all(target_os = "linux", target_env = "gnu")), allow(dead_code))]
fn idle_trim_due(lately: Duration, since_trim: Duration) -> bool {
    lately < IDLE_CPU && since_trim >= WORKED_CPU
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod trimmer {
    use super::*;
    use std::sync::{Condvar, Mutex, Once};
    use std::time::Instant;

    static REQUESTED: Mutex<bool> = Mutex::new(false);
    static WAKE: Condvar = Condvar::new();
    static START: Once = Once::new();

    pub(super) fn request() {
        if START.is_completed() {
            *REQUESTED.lock().unwrap_or_else(|p| p.into_inner()) = true;
            WAKE.notify_one();
        }
    }

    pub(super) fn start() {
        START.call_once(|| {
            let run = std::thread::Builder::new()
                .name("wks-memory".into())
                .spawn(run);
            if let Err(error) = run {
                tracing::warn!(%error, "no thread to give freed memory back");
            }
        });
    }

    /// Wait up to `limit` for a request, and take it.
    fn requested_within(limit: Duration) -> bool {
        let guard = REQUESTED.lock().unwrap_or_else(|p| p.into_inner());
        let (mut guard, _) = WAKE
            .wait_timeout_while(guard, limit, |requested| !*requested)
            .unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *guard)
    }

    fn run() {
        let mut at_trim = cpu_time();
        let mut at_look = at_trim;
        loop {
            let requested = requested_within(IDLE_LOOK);
            let now = cpu_time();
            if requested {
                std::thread::sleep(SETTLE);
                // What was asked for meanwhile is this trim's too.
                requested_within(Duration::ZERO);
            } else {
                let lately = now.saturating_sub(std::mem::replace(&mut at_look, now));
                if !idle_trim_due(lately, now.saturating_sub(at_trim)) {
                    continue;
                }
            }
            let took = trim();
            at_trim = cpu_time();
            std::thread::sleep(rest_after(took));
            at_look = cpu_time();
        }
    }

    fn trim() -> Duration {
        let started = Instant::now();
        // SAFETY: may be called from any thread at any time.
        let released = unsafe { libc::malloc_trim(0) } == 1;
        let took = started.elapsed();
        tracing::debug!(
            released,
            elapsed_ms = took.as_millis() as u64,
            "gave freed memory back"
        );
        took
    }

    /// Processor time this process has used, all threads.
    fn cpu_time() -> Duration {
        // SAFETY: fills in a plain struct of integers.
        let usage = unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut usage);
            usage
        };
        [usage.ru_utime, usage.ru_stime]
            .iter()
            .map(|t| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_trim_earns_a_longer_rest() {
        assert_eq!(rest_after(Duration::from_millis(1)), REST);
        assert_eq!(
            rest_after(Duration::from_millis(500)),
            Duration::from_secs(100)
        );
    }

    #[test]
    fn idle_trims_follow_work_and_do_not_repeat() {
        let (quiet, busy) = (Duration::from_millis(300), Duration::from_secs(20));
        assert!(idle_trim_due(quiet, busy));
        assert!(!idle_trim_due(busy, busy), "still working");
        assert!(!idle_trim_due(quiet, quiet), "nothing done since the last");
    }
}
