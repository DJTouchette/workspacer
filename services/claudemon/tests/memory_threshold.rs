//! Freed memory at the end of an arena goes back at once, without waiting for
//! a trim, which would leave it. On its own, as the threshold is the whole process's.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::io::Read;

/// Without allocating: a block still in use after the freed ones would keep
/// them from being the arena's end.
fn resident_mb() -> u64 {
    let mut buffer = [0; 256];
    let mut statm = std::fs::File::open("/proc/self/statm").unwrap();
    let length = statm.read(&mut buffer).unwrap();
    let text = std::str::from_utf8(&buffer[..length]).unwrap();
    let pages: u64 = text.split(' ').nth(1).unwrap().parse().unwrap();
    // SAFETY: only reads a constant of the system.
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64 / (1024 * 1024)
}

#[test]
fn an_arena_does_not_keep_its_freed_end() {
    claudemon::memory::keep_trimmed();
    // On a thread, so in an arena of its own.
    std::thread::spawn(|| {
        // What reading a large transcript does: glibc's own threshold goes to
        // twice the largest mapped block it saw freed, 60 MB here.
        drop(std::hint::black_box(vec![1u8; 30 * 1024 * 1024]));
        let before = resident_mb();
        let chat: Vec<Vec<u8>> = (0..5 * 1024).map(|_| vec![1u8; 8 * 1024]).collect();
        let held = resident_mb();
        assert!(held >= before + 35, "{before} MB, then {held}");
        drop(std::hint::black_box(chat));
        let after = resident_mb();
        assert!(after <= before + 8, "{after} MB of {held} still resident");
    })
    .join()
    .unwrap();
}
