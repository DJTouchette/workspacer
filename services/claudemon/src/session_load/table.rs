//! The machine's process table, as far as [`super`] needs it: who started
//! whom, which process group each is in, and the CPU time it has used.
//!
//! Read natively on each platform. A process this user may not look at is
//! left out; agents run as this user.

/// One process, as one read of the table saw it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Process {
    pub pid: u32,
    pub parent: u32,
    /// Its process group; 0 where there are none (Windows).
    pub group: u32,
    /// When it started, in the platform's own unit. With the pid this names
    /// one process for good: a reused pid has another start.
    pub started: u64,
    /// CPU time it used itself, in nanoseconds.
    pub cpu: u64,
    /// CPU time of the children it has waited for, and of theirs, in
    /// nanoseconds. Always 0 on Windows, which does not keep it.
    pub waited: u64,
    /// The program's name, without its path or arguments.
    pub name: String,
    /// It has exited and is only waiting to be collected.
    pub exited: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn signal((pid, started): (u32, u64), force: bool) {
    use nix::sys::signal::{kill, Signal};
    // 0 and 1 name no process of ours, and mean others to `kill`.
    let Some(raw) = i32::try_from(pid).ok().filter(|pid| *pid > 1) else {
        return;
    };
    if one(pid).is_some_and(|p| p.started == started && !p.exited) {
        let signal = if force {
            Signal::SIGKILL
        } else {
            Signal::SIGTERM
        };
        let _ = kill(nix::unistd::Pid::from_raw(raw), signal);
    }
}

#[cfg(target_os = "linux")]
mod platform {
    pub(super) use super::signal as end;
    use super::Process;

    /// USER_HZ is 100 for the /proc ABI on every architecture we ship.
    const TICK: u64 = 1_000_000_000 / 100;

    pub fn read() -> Vec<Process> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| one(entry.file_name().to_str()?.parse().ok()?))
            .collect()
    }

    pub fn one(pid: u32) -> Option<Process> {
        // A name need not be text: the kernel cuts it at 15 bytes, which can
        // be in the middle of a character.
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        parse(pid, &String::from_utf8_lossy(&stat))
    }

    /// `pid (comm) state ppid pgrp …`. The name may hold anything, spaces
    /// and parentheses included, so the fields start after the last `)`.
    pub(super) fn parse(pid: u32, stat: &str) -> Option<Process> {
        let (open, close) = (stat.find('(')?, stat.rfind(')')?);
        let fields: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
        // proc(5) counts from 1, and the state is field 3.
        let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
        Some(Process {
            pid,
            parent: field(4)? as u32,
            group: field(5)? as u32,
            started: field(22)?,
            cpu: (field(14)? + field(15)?) * TICK,
            waited: (field(16)? + field(17)?) * TICK,
            name: stat.get(open + 1..close)?.to_owned(),
            exited: matches!(*fields.first()?, "Z" | "X"),
        })
    }

    /// Memory only this process holds: what it has resident, less the pages
    /// backed by files or shared memory, which would count once for each of
    /// many processes of one program.
    pub fn memory(pid: u32) -> Option<u64> {
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let mut pages = statm.split_whitespace().skip(1).map(str::parse::<u64>);
        let (resident, shared) = (pages.next()?.ok()?, pages.next()?.ok()?);
        // SAFETY: reads a constant of the running system.
        let page = unsafe { nix::libc::sysconf(nix::libc::_SC_PAGESIZE) };
        Some(resident.saturating_sub(shared) * u64::try_from(page).ok()?)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    pub(super) use super::signal as end;
    use super::Process;
    use nix::libc;
    use std::mem::{size_of, MaybeUninit};

    pub fn read() -> Vec<Process> {
        // Sized for what runs now with room for what starts meanwhile.
        // SAFETY: a null buffer only asks for the count.
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let mut pids = vec![0i32; usize::try_from(count).unwrap_or(0) + 256];
        // SAFETY: the buffer is as long as the size says.
        let filled = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (pids.len() * size_of::<i32>()) as i32,
            )
        };
        pids.truncate(usize::try_from(filled).unwrap_or(0));
        pids.into_iter()
            .filter_map(|pid| one(u32::try_from(pid).ok()?))
            .collect()
    }

    pub fn one(pid: u32) -> Option<Process> {
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: a buffer of exactly the size this flavor fills. The 1
        // includes processes that exited and are not collected yet.
        let got = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTBSDINFO,
                1,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if got != size {
            return None;
        }
        // SAFETY: filled in full.
        let info = unsafe { info.assume_init() };
        // Of an exited one, or another user's, there is none to read.
        let usage = usage(pid);
        let time = |ticks: fn(&libc::rusage_info_v2) -> u64| {
            usage.as_ref().map_or(0, |usage| nanoseconds(ticks(usage)))
        };
        Some(Process {
            pid,
            parent: info.pbi_ppid,
            group: info.pbi_pgid,
            started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            cpu: time(|u| u.ri_user_time + u.ri_system_time),
            waited: time(|u| u.ri_child_user_time + u.ri_child_system_time),
            name: name(&info),
            exited: info.pbi_status == libc::SZOMB,
        })
    }

    /// `pbi_name` holds twice as much of the name as `pbi_comm`, but is
    /// empty for some processes.
    fn name(info: &libc::proc_bsdinfo) -> String {
        let text = |bytes: &[libc::c_char]| {
            let bytes: Vec<u8> = bytes
                .iter()
                .take_while(|byte| **byte != 0)
                .map(|byte| *byte as u8)
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        };
        let long = text(&info.pbi_name);
        if long.is_empty() {
            text(&info.pbi_comm)
        } else {
            long
        }
    }

    fn usage(pid: u32) -> Option<libc::rusage_info_v2> {
        let mut usage = MaybeUninit::<libc::rusage_info_v2>::zeroed();
        // SAFETY: the buffer is the struct this flavor fills.
        let result = unsafe {
            libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V2, usage.as_mut_ptr().cast())
        };
        // SAFETY: filled on success.
        (result == 0).then(|| unsafe { usage.assume_init() })
    }

    /// `rusage_info` counts in Mach time, which is not nanoseconds on Apple
    /// silicon.
    #[allow(deprecated)] // the mach2 crate is not worth one call
    fn nanoseconds(ticks: u64) -> u64 {
        static SCALE: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
        let (numer, denom) = *SCALE.get_or_init(|| {
            let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
            // SAFETY: a valid out pointer.
            let result = unsafe { libc::mach_timebase_info(&mut info) };
            if result == 0 && info.denom > 0 {
                (info.numer.into(), info.denom.into())
            } else {
                (1, 1)
            }
        });
        (u128::from(ticks) * u128::from(numer) / u128::from(denom)) as u64
    }

    /// The footprint, which is what Activity Monitor shows as Memory.
    pub fn memory(pid: u32) -> Option<u64> {
        usage(pid).map(|usage| usage.ri_phys_footprint)
    }
}

#[cfg(windows)]
mod platform {
    use super::Process;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, TerminateProcess,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: a handle this struct owns, closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    fn open(pid: u32) -> Option<Owned> {
        open_to(PROCESS_QUERY_LIMITED_INFORMATION, pid)
    }

    fn open_to(access: u32, pid: u32) -> Option<Owned> {
        // SAFETY: no pointers.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        (!handle.is_null()).then_some(Owned(handle))
    }

    pub fn read() -> Vec<Process> {
        list(None)
    }

    pub fn one(pid: u32) -> Option<Process> {
        list(Some(pid)).pop()
    }

    /// 1970, as `FILETIME` counts: 100 ns since 1601.
    const TO_1970: u64 = 116_444_736_000_000_000;

    /// When the process `pid` started.
    pub fn started(pid: u32) -> Option<std::time::SystemTime> {
        let since = one(pid)?.started.checked_sub(TO_1970)?;
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(since * 100))
    }

    fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(u64::MAX, |since| TO_1970 + (since.as_nanos() / 100) as u64)
    }

    fn list(only: Option<u32>) -> Vec<Process> {
        let asked = now();
        // SAFETY: no pointers.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let snapshot = Owned(snapshot);
        // SAFETY: plain data; `dwSize` is what the call checks.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = Vec::new();
        // SAFETY: a live snapshot and a valid entry, here and below.
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        while more != 0 {
            if only.is_none_or(|pid| pid == entry.th32ProcessID) {
                // One created since took over a listed pid: the entry's
                // name and parent are not its. (Later than now is an old
                // one, from before the clock was set back.)
                found.extend(timed(&entry).filter(|p| p.started <= asked || p.started > now()));
            }
            more = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        found
    }

    pub fn end((pid, started): (u32, u64), force: bool) {
        if !force {
            return;
        }
        // While this is open its pid names no other process.
        let Some(process) = open_to(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, pid)
        else {
            return;
        };
        if one(pid).is_some_and(|p| p.started == started && !p.exited) {
            // SAFETY: an open handle.
            unsafe { TerminateProcess(process.0, 1) };
        }
    }

    fn timed(entry: &PROCESSENTRY32W) -> Option<Process> {
        let process = open(entry.th32ProcessID)?;
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        let mut code = 0u32;
        // SAFETY: an open handle and valid, distinct out pointers.
        let read = unsafe {
            GetProcessTimes(process.0, created, exited, kernel, user) != 0
                && GetExitCodeProcess(process.0, &mut code) != 0
        };
        if !read {
            return None;
        }
        // Counts of 100 ns.
        let [created, _, kernel, user] =
            times.map(|t| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime));
        let end = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        Some(Process {
            pid: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            group: 0,
            started: created,
            cpu: (kernel + user) * 100,
            waited: 0,
            name: name.strip_suffix(".exe").unwrap_or(&name).to_owned(),
            exited: code != STILL_ACTIVE as u32,
        })
    }

    pub fn memory(pid: u32) -> Option<u64> {
        let process = open(pid)?;
        // SAFETY: plain data.
        let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        memory.cb = size;
        // SAFETY: the extended struct starts with the plain one, and `size`
        // says which of the two this is.
        let read = unsafe {
            K32GetProcessMemoryInfo(
                process.0,
                (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),
                size,
            )
        };
        (read != 0).then_some(memory.PrivateUsage as u64)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::Process;
    pub fn read() -> Vec<Process> {
        Vec::new()
    }
    pub fn one(_: u32) -> Option<Process> {
        None
    }
    pub fn memory(_: u32) -> Option<u64> {
        None
    }
    pub fn end(_: (u32, u64), _: bool) {}
}

/// Every process this user may look at.
pub(super) fn read() -> Vec<Process> {
    platform::read()
}

/// One process, if it is there.
pub(super) fn one(pid: u32) -> Option<Process> {
    platform::one(pid)
}

#[cfg(windows)]
pub(crate) use platform::started;

/// Ask the process of this pid and start to end, or make it. Windows has no
/// asking, so there only `force` does anything.
pub(super) fn end(process: (u32, u64), force: bool) {
    platform::end(process, force);
}

/// The memory a process holds that is its own, in bytes.
pub(super) fn memory(pid: u32) -> Option<u64> {
    platform::memory(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_with_spaces_and_parentheses_does_not_shift_the_fields() {
        let stat = "42 (a) b (c) S 7 40 40 0 -1 0 0 0 0 0 150 50 30 20 20 0 1 0 9000 1 1";
        assert_eq!(
            platform::parse(42, stat),
            Some(Process {
                pid: 42,
                parent: 7,
                group: 40,
                started: 9000,
                cpu: 2_000_000_000,
                waited: 500_000_000,
                name: "a) b (c".into(),
                exited: false,
            })
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn this_process_is_in_the_table_with_its_time_and_memory() {
        let me = std::process::id();
        let before = one(me).expect("this process");
        // CPU time is really counted, in nanoseconds and not in some other
        // unit: burn a known amount and compare it with the clock's.
        let began = std::time::Instant::now();
        let mut x = 0u64;
        while began.elapsed() < std::time::Duration::from_millis(400) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let table = read();
        let after = table.iter().find(|p| p.pid == me).expect("listed");
        assert_eq!(after.started, before.started);
        assert!(!after.exited);
        assert!(!after.name.is_empty());
        let burned = after.cpu - before.cpu;
        // Other tests of this process run beside this one, and a loaded
        // machine gives this thread less than the whole time.
        assert!(burned > 40_000_000, "{burned}");
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
        let most = began.elapsed().as_nanos() as u64 * (cores + 1);
        assert!(burned < most, "{burned} of at most {most}");
        assert!(memory(me).expect("memory") > 1024 * 1024);
    }

    /// A build is mostly short processes: what they used must not be lost
    /// with them.
    #[cfg(unix)]
    #[test]
    fn a_collected_childs_time_moves_to_its_parent() {
        let mut shell = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "/bin/sh -c 'i=0; while [ $i -lt 300000 ]; do i=$((i+1)); done'; echo; exec sleep 60",
            ])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(shell.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let waited = one(shell.id()).unwrap().waited;
        let _ = shell.kill();
        let _ = shell.wait();
        assert!(waited > 10_000_000, "{waited}");
    }
}
