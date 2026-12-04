//! `wks-shim`: owns one agent process so the engine can come and go.
//!
//! ```text
//! wks-shim run --dir <state dir> --socket <path> [--orphan-secs <n>] [--pty <cols>x<rows>] -- <program> [args...]
//! wks-shim --version
//! ```
//!
//! `run` daemonizes: the process the engine started prints
//! `ready <shim pid> <agent pid>` once the shim is serving and exits at once,
//! so the engine never has a long-lived child to reap and the shim is in no
//! process group or session of the engine's. The agent inherits the shim's
//! working directory and environment, which the engine sets on the shim.
//!
//! Lifetime rules:
//! - The agent leads its own process group, and on Linux dies with the shim
//!   (`PR_SET_PDEATHSIG`). When it exits, the shim SIGKILLs the rest of its
//!   group, like the engine's own provider teardown, then reports the exit.
//! - The shim never stops the agent because the engine went away. It stops it
//!   on [`ToShim::Stop`], or once no engine has been connected for the orphan
//!   timeout, so a crashed engine that never comes back leaks nothing.
//! - After the agent is gone and the engine has released it (or the orphan
//!   timeout passed), the shim deletes its state directory and socket.
//! - With `--pty` the agent runs on a terminal the shim allocates (it leads
//!   a session of its own with that terminal as its controlling tty) instead
//!   of pipes; its output is the stdout stream, its input stdin.
//!
//! See the library docs for the protocol and the journal.

fn main() {
    #[cfg(unix)]
    std::process::exit(unix::main());
    #[cfg(not(unix))]
    {
        eprintln!("wks-shim: this platform is not supported yet");
        std::process::exit(2);
    }
}

#[cfg(unix)]
mod unix {
    use std::ffi::OsString;
    use std::fs::{self, DirBuilder, File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use workspacer_shim::{
        decode_bytes, encode_bytes, journal, to_line, FromShim, ShimInfo, Stream, ToShim,
        JOURNAL_FILE, LOG_FILE, PROTOCOL, SHIM_FILE,
    };

    /// Default when the engine passes no `--orphan-secs`.
    const DEFAULT_ORPHAN: Duration = Duration::from_secs(30 * 60);
    /// How long the agent gets after an orphan timeout closes its stdin.
    const ORPHAN_GRACE: Duration = Duration::from_secs(3);
    /// Between SIGTERM and SIGKILL.
    const TERM_GRACE: Duration = Duration::from_secs(2);
    /// How long the agent's remaining output may take to drain after it exits.
    const DRAIN_LIMIT: Duration = Duration::from_secs(2);
    /// Journal records are chunked below this.
    const CHUNK: usize = 64 * 1024;

    struct Args {
        dir: PathBuf,
        socket: PathBuf,
        orphan: Duration,
        pty: Option<(u16, u16)>,
        program: OsString,
        args: Vec<OsString>,
    }

    enum Cli {
        Version,
        Run(Args),
    }

    fn parse(mut argv: impl Iterator<Item = OsString>) -> Result<Cli, String> {
        match argv.next().as_deref().and_then(|a| a.to_str()) {
            Some("--version") => return Ok(Cli::Version),
            Some("run") => {}
            _ => return Err("usage: wks-shim run --dir <dir> --socket <path> [--orphan-secs <n>] [--pty <cols>x<rows>] -- <program> [args...]".into()),
        }
        let (mut dir, mut socket, mut orphan, mut pty) = (None, None, DEFAULT_ORPHAN, None);
        loop {
            let flag = argv.next().ok_or("missing `--` before the agent command")?;
            let mut value = || argv.next().ok_or(format!("{flag:?} needs a value"));
            match flag.to_str() {
                Some("--") => break,
                Some("--dir") => dir = Some(PathBuf::from(value()?)),
                Some("--socket") => socket = Some(PathBuf::from(value()?)),
                Some("--orphan-secs") => {
                    let secs = value()?;
                    let secs = secs
                        .to_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or("--orphan-secs takes a whole number of seconds")?;
                    orphan = Duration::from_secs(secs);
                }
                Some("--pty") => {
                    let size = value()?;
                    pty = Some(
                        size.to_str()
                            .and_then(|s| s.split_once('x'))
                            .and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)))
                            .filter(|&(c, r): &(u16, u16)| c > 0 && r > 0)
                            .ok_or("--pty takes <cols>x<rows>")?,
                    );
                }
                _ => return Err(format!("unknown argument {flag:?}")),
            }
        }
        let program = argv.next().ok_or("missing the agent command after `--`")?;
        Ok(Cli::Run(Args {
            dir: dir.ok_or("--dir is required")?,
            socket: socket.ok_or("--socket is required")?,
            orphan,
            pty,
            program,
            args: argv.collect(),
        }))
    }

    pub fn main() -> i32 {
        match parse(std::env::args_os().skip(1)) {
            Ok(Cli::Version) => {
                println!("wks-shim {} protocol {PROTOCOL}", env!("CARGO_PKG_VERSION"));
                0
            }
            Ok(Cli::Run(args)) => launch(args),
            Err(error) => {
                eprintln!("wks-shim: {error}");
                2
            }
        }
    }

    /// Fork; the parent relays the daemon's first line and exits.
    fn launch(args: Args) -> i32 {
        let mut fds = [0; 2];
        // SAFETY: plain syscalls on a fresh array; still single-threaded here.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            eprintln!("wks-shim: pipe: {}", io::Error::last_os_error());
            return 1;
        }
        let (read_end, write_end) = (fds[0], fds[1]);
        // Close-on-exec: the agent must not inherit the write end, or the
        // launcher would wait for an EOF that only comes when the agent exits.
        for fd in fds {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        match unsafe { libc::fork() } {
            -1 => {
                eprintln!("wks-shim: fork: {}", io::Error::last_os_error());
                1
            }
            0 => {
                // SAFETY: we own both descriptors; the read end is the parent's.
                unsafe { libc::close(read_end) };
                let ready = unsafe { File::from_raw_fd(write_end) };
                daemon(args, ready)
            }
            _ => {
                unsafe { libc::close(write_end) };
                let mut first = String::new();
                let mut pipe = unsafe { File::from_raw_fd(read_end) };
                let _ = pipe.read_to_string(&mut first);
                if first.starts_with("ready ") {
                    print!("{first}");
                    0
                } else if first.is_empty() {
                    eprintln!("wks-shim: exited before it was ready");
                    1
                } else {
                    eprint!("wks-shim: {first}");
                    1
                }
            }
        }
    }

    fn daemon(args: Args, mut ready: File) -> ! {
        // A session of its own: no terminal, and no signal the engine's
        // process group or session receives reaches the shim.
        unsafe { libc::setsid() };
        let shim = match Shim::start(&args) {
            Ok(shim) => shim,
            Err(error) => {
                let _ = writeln!(ready, "error: {error}");
                let _ = fs::remove_dir_all(&args.dir);
                std::process::exit(1);
            }
        };
        let _ = writeln!(ready, "ready {} {}", shim.shim_pid, shim.child_pid);
        drop(ready);
        redirect_stdio(&args.dir.join(LOG_FILE));
        shim.run()
    }

    fn redirect_stdio(log: &std::path::Path) {
        let null = OpenOptions::new().read(true).open("/dev/null");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(log);
        use std::os::fd::AsRawFd;
        // SAFETY: dup2 onto the standard descriptors; the sources stay open
        // for the duration of the calls.
        unsafe {
            if let Ok(null) = &null {
                libc::dup2(null.as_raw_fd(), 0);
            }
            if let Ok(log) = &log {
                libc::dup2(log.as_raw_fd(), 1);
                libc::dup2(log.as_raw_fd(), 2);
            }
        }
    }

    fn log(message: std::fmt::Arguments) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        eprintln!("{secs} {message}");
    }

    enum StdinOp {
        Write(Vec<u8>),
        Close,
    }

    struct Client {
        id: u64,
        /// Live frames, written by the client's writer thread.
        tx: mpsc::Sender<Vec<u8>>,
        /// To close the connection when a newer client takes over.
        stream: UnixStream,
        writer: Option<JoinHandle<()>>,
    }

    struct State {
        journal: File,
        end: u64,
        client: Option<Client>,
        next_client: u64,
        detached_since: Instant,
        exit: Option<(Option<i32>, Option<i32>)>,
        /// The agent has been reaped: its process group id may be reused, so
        /// no group signal may follow.
        reaped: bool,
        stopping: bool,
        /// Remove the state and exit as soon as the agent is gone.
        finishing: bool,
        stdin: Option<mpsc::Sender<StdinOp>>,
        /// A terminal agent's window size.
        size: Option<(u16, u16)>,
    }

    struct Shared {
        dir: PathBuf,
        socket: PathBuf,
        shim_pid: u32,
        child_pid: i32,
        orphan: Duration,
        /// A terminal agent's PTY master, kept for resizing and job lookup.
        master: Option<File>,
        state: Mutex<State>,
        changed: Condvar,
    }

    impl Shared {
        fn lock(&self) -> MutexGuard<'_, State> {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }
    }

    struct Shim {
        shared: Arc<Shared>,
        listener: UnixListener,
        shim_pid: u32,
        child_pid: i32,
        pipes: Option<Pipes>,
    }

    /// The agent's input and output ends: pipes, or a terminal's master.
    struct Pipes {
        stdin: Box<dyn Write + Send>,
        stdout: Box<dyn Read + Send>,
        stderr: Option<Box<dyn Read + Send>>,
    }

    /// A new terminal: `(master, slave)`, both close-on-exec.
    fn open_pty(cols: u16, rows: u16) -> io::Result<(File, File)> {
        let (mut master, mut slave) = (0, 0);
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: out-parameters are valid; name and termios may be null.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size as *const libc::winsize as *mut libc::winsize,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        for fd in [master, slave] {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        // SAFETY: openpty handed us both descriptors.
        Ok(unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) })
    }

    impl Shim {
        fn start(args: &Args) -> io::Result<Self> {
            let private =
                |path: &std::path::Path| DirBuilder::new().recursive(true).mode(0o700).create(path);
            private(&args.dir)?;
            fs::set_permissions(&args.dir, fs::Permissions::from_mode(0o700))?;
            if let Some(parent) = args.socket.parent() {
                private(parent)?;
            }
            match fs::symlink_metadata(&args.socket) {
                Ok(meta) if meta.file_type().is_socket() => fs::remove_file(&args.socket)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "socket path exists and is not a socket",
                    ))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let listener = UnixListener::bind(&args.socket)?;
            fs::set_permissions(&args.socket, fs::Permissions::from_mode(0o600))?;
            let journal = OpenOptions::new()
                .create_new(true)
                .append(true)
                .mode(0o600)
                .open(args.dir.join(JOURNAL_FILE))?;

            let shim_pid = std::process::id();
            let mut command = Command::new(&args.program);
            command.args(&args.args);
            let terminal = match args.pty {
                Some((cols, rows)) => {
                    let (master, slave) = open_pty(cols, rows)?;
                    command
                        .stdin(Stdio::from(slave.try_clone()?))
                        .stdout(Stdio::from(slave.try_clone()?))
                        .stderr(Stdio::from(slave));
                    Some(master)
                }
                None => {
                    command
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    None
                }
            };
            let on_terminal = terminal.is_some();
            let parent = shim_pid as libc::pid_t;
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(move || {
                    if on_terminal {
                        // A session of its own (so also its own group) with
                        // the terminal as its controlling tty, as a terminal
                        // emulator would start a shell.
                        if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                    } else if libc::setpgid(0, 0) != 0 {
                        // Its own group, so teardown reaches everything it starts.
                        return Err(io::Error::last_os_error());
                    }
                    #[cfg(target_os = "linux")]
                    {
                        // Dies with the shim. This thread (main) lives as long
                        // as the shim, which is what PDEATHSIG watches.
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        if libc::getppid() != parent {
                            return Err(io::Error::from_raw_os_error(libc::ESRCH));
                        }
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = parent;
                    Ok(())
                });
            }
            let mut child = command.spawn()?;
            // The terminal's slave ends went to the child with the command.
            drop(command);
            let child_pid = child.id() as i32;
            let pipes = match &terminal {
                Some(master) => Pipes {
                    stdin: Box::new(master.try_clone()?),
                    stdout: Box::new(master.try_clone()?),
                    stderr: None,
                },
                None => Pipes {
                    stdin: Box::new(child.stdin.take().expect("piped stdin")),
                    stdout: Box::new(child.stdout.take().expect("piped stdout")),
                    stderr: Some(Box::new(child.stderr.take().expect("piped stderr"))),
                },
            };
            // The handle is not needed: exit is observed with waitid below.
            drop(child);

            let info = ShimInfo {
                proto: PROTOCOL,
                shim_pid,
                child_pid: child_pid as u32,
                socket: args.socket.clone(),
                started_at_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
            };
            let tmp = args.dir.join(format!("{SHIM_FILE}.tmp"));
            {
                let mut file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&tmp)?;
                file.write_all(&serde_json::to_vec_pretty(&info).map_err(io::Error::other)?)?;
                file.sync_all()?;
            }
            fs::rename(&tmp, args.dir.join(SHIM_FILE))?;

            let shared = Arc::new(Shared {
                dir: args.dir.clone(),
                socket: args.socket.clone(),
                shim_pid,
                child_pid,
                orphan: args.orphan,
                master: terminal,
                state: Mutex::new(State {
                    journal,
                    end: 0,
                    client: None,
                    next_client: 0,
                    detached_since: Instant::now(),
                    exit: None,
                    reaped: false,
                    stopping: false,
                    finishing: false,
                    stdin: None,
                    size: args.pty,
                }),
                changed: Condvar::new(),
            });
            Ok(Self {
                shared,
                listener,
                shim_pid,
                child_pid,
                pipes: Some(pipes),
            })
        }

        fn run(mut self) -> ! {
            let shared = self.shared.clone();
            let pipes = self.pipes.take().expect("pipes taken once");
            let (stdin_tx, stdin_rx) = mpsc::channel();
            shared.lock().stdin = Some(stdin_tx);
            std::thread::spawn(move || pump_stdin(stdin_rx, pipes.stdin));
            let mut readers = vec![spawn_output(shared.clone(), pipes.stdout, Stream::Stdout)];
            if let Some(stderr) = pipes.stderr {
                readers.push(spawn_output(shared.clone(), stderr, Stream::Stderr));
            }
            {
                let shared = shared.clone();
                std::thread::spawn(move || monitor(shared, readers));
            }
            {
                let shared = shared.clone();
                let listener = self.listener;
                std::thread::spawn(move || {
                    for stream in listener.incoming() {
                        match stream {
                            Ok(stream) => {
                                let shared = shared.clone();
                                std::thread::spawn(move || serve_client(shared, stream));
                            }
                            Err(error) => log(format_args!("accept failed: {error}")),
                        }
                    }
                });
            }
            log(format_args!(
                "serving agent {} on {}",
                self.child_pid,
                shared.socket.display()
            ));

            // Main thread: the orphan clock, and finishing once released.
            let mut state = shared.lock();
            loop {
                if state.finishing && state.exit.is_some() {
                    break;
                }
                if state.client.is_none()
                    && !state.stopping
                    && state.detached_since.elapsed() >= shared.orphan
                {
                    log(format_args!(
                        "no engine for {:?}; stopping the agent",
                        shared.orphan
                    ));
                    drop(state);
                    begin_stop(&shared, ORPHAN_GRACE);
                    state = shared.lock();
                    continue;
                }
                state = shared
                    .changed
                    .wait_timeout(state, Duration::from_secs(1))
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0;
            }
            // Let the client see everything queued for it (the Exited frame).
            let client = state.client.take();
            drop(state);
            if let Some(mut client) = client {
                drop(client.tx);
                if let Some(writer) = client.writer.take() {
                    join_within(writer, Duration::from_secs(1));
                }
                let _ = client.stream.shutdown(std::net::Shutdown::Both);
            }
            let _ = fs::remove_file(&shared.socket);
            let _ = fs::remove_dir_all(&shared.dir);
            log(format_args!("released; exiting"));
            std::process::exit(0)
        }
    }

    fn join_within(handle: JoinHandle<()>, limit: Duration) {
        let deadline = Instant::now() + limit;
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }

    /// Append one record; returns its offset. The header and payload go out
    /// in one write, so a record is never split by another thread's.
    fn append(state: &mut State, stream: Stream, data: &[u8]) -> io::Result<u64> {
        let at = state.end;
        let mut record = Vec::with_capacity(journal::HEADER + data.len());
        record.extend_from_slice(&journal::header(stream, data.len()));
        record.extend_from_slice(data);
        state.journal.write_all(&record)?;
        state.end += record.len() as u64;
        Ok(at)
    }

    fn spawn_output(
        shared: Arc<Shared>,
        mut pipe: impl Read + Send + 'static,
        stream: Stream,
    ) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let mut buf = vec![0u8; CHUNK];
            loop {
                // A terminal's master reads EIO once every slave end is
                // closed: that is its end of output.
                let n = match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let data = &buf[..n];
                let mut state = shared.lock();
                let at = match append(&mut state, stream, data) {
                    Ok(at) => at,
                    Err(error) => {
                        // Still forwarded live; a later replay will miss it.
                        log(format_args!("journal write failed: {error}"));
                        state.end
                    }
                };
                if let Some(client) = &state.client {
                    let _ = client.tx.send(to_line(&FromShim::Out {
                        s: stream,
                        at,
                        d: encode_bytes(data),
                    }));
                }
            }
        })
    }

    fn pump_stdin(ops: mpsc::Receiver<StdinOp>, mut stdin: Box<dyn Write + Send>) {
        for op in ops {
            match op {
                StdinOp::Write(data) => {
                    if stdin.write_all(&data).and_then(|()| stdin.flush()).is_err() {
                        break;
                    }
                }
                StdinOp::Close => break,
            }
        }
    }

    /// Observe the agent's exit, take its group down, let its output drain,
    /// then reap it and report.
    fn monitor(shared: Arc<Shared>, readers: Vec<JoinHandle<()>>) {
        let pid = shared.child_pid;
        loop {
            // SAFETY: zeroed siginfo is a valid out-parameter.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if result == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
        // Whatever the agent started goes with it, while the unreaped agent
        // still pins the group id.
        {
            let state = shared.lock();
            if !state.reaped {
                unsafe { libc::killpg(pid, libc::SIGKILL) };
            }
        }
        let deadline = Instant::now() + DRAIN_LIMIT;
        for reader in readers {
            join_within(reader, deadline.saturating_duration_since(Instant::now()));
        }
        let mut state = shared.lock();
        let mut status = 0;
        let reaped = unsafe { libc::waitpid(pid, &mut status, 0) } == pid;
        state.reaped = true;
        let exit = if !reaped {
            (None, None)
        } else if libc::WIFEXITED(status) {
            (Some(libc::WEXITSTATUS(status)), None)
        } else if libc::WIFSIGNALED(status) {
            (None, Some(libc::WTERMSIG(status)))
        } else {
            (None, None)
        };
        state.exit = Some(exit);
        state.stdin = None;
        if let Some(client) = &state.client {
            let _ = client.tx.send(to_line(&FromShim::Exited {
                code: exit.0,
                signal: exit.1,
            }));
        }
        log(format_args!(
            "agent {pid} exited: code {:?} signal {:?}",
            exit.0, exit.1
        ));
        shared.changed.notify_all();
    }

    fn signal_group(shared: &Shared, signal: libc::c_int) {
        let state = shared.lock();
        if !state.reaped {
            unsafe { libc::killpg(shared.child_pid, signal) };
            // A terminal agent's foreground job may be a group of its own
            // (a shell job, a TUI's child); it is in the agent's session.
            if let Some(job) = foreground_job(shared) {
                unsafe { libc::killpg(job, signal) };
            }
        }
    }

    /// The terminal's foreground process group, when it belongs to the
    /// agent's session and is not the agent's own group.
    fn foreground_job(shared: &Shared) -> Option<libc::pid_t> {
        use std::os::fd::AsRawFd;
        let master = shared.master.as_ref()?.as_raw_fd();
        let job = unsafe { libc::tcgetpgrp(master) };
        let session = unsafe { libc::getsid(job) };
        (job > 0 && job != shared.child_pid && session == shared.child_pid).then_some(job)
    }

    /// Set a terminal agent's window size, and make sure its foreground job
    /// hears about it even when the size did not change (a redraw).
    fn resize(shared: &Shared, cols: u16, rows: u16) {
        use std::os::fd::AsRawFd;
        let Some(master) = shared.master.as_ref() else {
            return;
        };
        let mut state = shared.lock();
        if state.reaped {
            return;
        }
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
        if state.size == Some((cols, rows)) {
            let job = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
            if job > 0 {
                unsafe { libc::killpg(job, libc::SIGWINCH) };
            }
        }
        state.size = Some((cols, rows));
    }

    fn wait_exit(shared: &Shared, limit: Duration) -> bool {
        let state = shared.lock();
        shared
            .changed
            .wait_timeout_while(state, limit, |state| state.exit.is_none())
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0
            .exit
            .is_some()
    }

    /// Stop the agent (if it is running) and finish once it is gone.
    fn begin_stop(shared: &Arc<Shared>, grace: Duration) {
        {
            let mut state = shared.lock();
            state.finishing = true;
            shared.changed.notify_all();
            if state.stopping || state.exit.is_some() {
                return;
            }
            state.stopping = true;
            if let Some(stdin) = state.stdin.take() {
                let _ = stdin.send(StdinOp::Close);
            }
        }
        let shared = shared.clone();
        std::thread::spawn(move || {
            if wait_exit(&shared, grace) {
                return;
            }
            signal_group(&shared, libc::SIGTERM);
            if wait_exit(&shared, TERM_GRACE) {
                return;
            }
            signal_group(&shared, libc::SIGKILL);
        });
    }

    fn send(stream: &mut UnixStream, message: &FromShim) -> io::Result<()> {
        stream.write_all(&to_line(message))
    }

    /// Replay records `[from, end)` straight onto the connection.
    fn replay(
        stream: &mut UnixStream,
        reader: &mut journal::Reader<BufReader<File>>,
    ) -> io::Result<()> {
        while let Some(record) = reader.next_record()? {
            send(
                stream,
                &FromShim::Out {
                    s: record.stream,
                    at: record.offset,
                    d: encode_bytes(&record.data),
                },
            )?;
        }
        Ok(())
    }

    fn serve_client(shared: Arc<Shared>, stream: UnixStream) {
        if let Err(error) = serve_client_inner(&shared, stream) {
            log(format_args!("client ended: {error}"));
        }
    }

    fn serve_client_inner(shared: &Arc<Shared>, mut stream: UnixStream) -> io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?);
        let mut first = String::new();
        lines.read_line(&mut first)?;
        let from = match serde_json::from_str::<ToShim>(first.trim()) {
            Ok(ToShim::Hello { proto, from }) if proto == PROTOCOL => from,
            Ok(ToShim::Hello { proto, .. }) => {
                let message =
                    format!("protocol {proto} is not supported (this shim speaks {PROTOCOL})");
                send(
                    &mut stream,
                    &FromShim::Error {
                        message: message.clone(),
                    },
                )?;
                return Err(io::Error::other(message));
            }
            _ => {
                send(
                    &mut stream,
                    &FromShim::Error {
                        message: "expected hello".into(),
                    },
                )?;
                return Err(io::Error::other("no hello"));
            }
        };

        // Take over from any earlier client before replaying, so its frames
        // stop and the journal end we report is final for phase one.
        let (id, end, size) = {
            let mut state = shared.lock();
            if let Some(old) = state.client.take() {
                let _ = old.stream.shutdown(std::net::Shutdown::Both);
            }
            state.next_client += 1;
            (state.next_client, state.end, state.size)
        };
        send(
            &mut stream,
            &FromShim::Welcome {
                proto: PROTOCOL,
                shim_pid: shared.shim_pid,
                child_pid: shared.child_pid as u32,
                end,
                size: size.map(|(cols, rows)| [cols, rows]),
            },
        )?;
        if from > end {
            send(
                &mut stream,
                &FromShim::Error {
                    message: format!("offset {from} is past the journal end {end}"),
                },
            )?;
            return Err(io::Error::other("offset past end"));
        }
        // Phase one, without the lock: the bulk of the journal.
        let mut file = File::open(shared.dir.join(JOURNAL_FILE))?;
        file.seek(SeekFrom::Start(from))?;
        let mut reader = journal::Reader::new(BufReader::new(file), from, end);
        replay(&mut stream, &mut reader)?;
        // Phase two, under the lock: whatever arrived meanwhile, then live.
        {
            let mut state = shared.lock();
            if state.next_client != id {
                // A newer client arrived during phase one; it takes over.
                return Ok(());
            }
            let mut tail = journal::Reader::new(reader_into_inner(reader)?, end, state.end);
            replay(&mut stream, &mut tail)?;
            send(&mut stream, &FromShim::Live { at: state.end })?;
            if let Some((code, signal)) = state.exit {
                send(&mut stream, &FromShim::Exited { code, signal })?;
            }
            let (tx, rx) = mpsc::channel::<Vec<u8>>();
            let mut out = stream.try_clone()?;
            let writer = std::thread::spawn(move || {
                for line in rx {
                    if out.write_all(&line).is_err() {
                        break;
                    }
                }
            });
            state.client = Some(Client {
                id,
                tx,
                stream: stream.try_clone()?,
                writer: Some(writer),
            });
            shared.changed.notify_all();
        }

        let mut line = String::new();
        let result = loop {
            line.clear();
            match lines.read_line(&mut line) {
                Ok(0) => break Ok(()),
                Ok(_) => {}
                Err(error) => break Err(error),
            }
            let message = match serde_json::from_str::<ToShim>(line.trim()) {
                Ok(message) => message,
                Err(error) => {
                    log(format_args!("ignoring an unreadable message: {error}"));
                    continue;
                }
            };
            match message {
                ToShim::In { d } => {
                    let Ok(data) = decode_bytes(&d) else { continue };
                    let mut state = shared.lock();
                    let Some(stdin) = state.stdin.clone() else {
                        continue;
                    };
                    if let Err(error) = append(&mut state, Stream::Stdin, &data) {
                        log(format_args!("journal write failed: {error}"));
                    }
                    let _ = stdin.send(StdinOp::Write(data));
                }
                ToShim::CloseStdin => {
                    if let Some(stdin) = shared.lock().stdin.take() {
                        let _ = stdin.send(StdinOp::Close);
                    }
                }
                ToShim::Stop { grace_ms } => begin_stop(shared, Duration::from_millis(grace_ms)),
                ToShim::Resize { cols, rows } => resize(shared, cols, rows),
                ToShim::Signal { signal } => signal_group(shared, signal),
                ToShim::Hello { .. } => log(format_args!("ignoring a repeated hello")),
            }
        };
        let mut state = shared.lock();
        if state.client.as_ref().is_some_and(|client| client.id == id) {
            state.client = None;
            state.detached_since = Instant::now();
            shared.changed.notify_all();
        }
        result
    }

    /// The phase-one reader's file, positioned right after its last record.
    fn reader_into_inner(reader: journal::Reader<BufReader<File>>) -> io::Result<BufReader<File>> {
        let offset = reader.offset();
        let mut file = reader_file(reader);
        file.seek(SeekFrom::Start(offset))?;
        Ok(BufReader::new(file))
    }

    fn reader_file(reader: journal::Reader<BufReader<File>>) -> File {
        reader.into_inner().into_inner()
    }
}
