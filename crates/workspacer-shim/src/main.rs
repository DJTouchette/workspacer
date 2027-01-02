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
//! - An agent marked as an unadopted pre-warm ([`PREWARM_FILE`] in its state
//!   directory) is killed outright as soon as its engine goes, and once no
//!   engine has been connected for the pre-warm window (`--prewarm-secs`,
//!   default 60 s, never longer than the orphan timeout) — which covers an
//!   engine that died before it ever connected — rather than wound down: it
//!   took no turn, and a CLI that exits on its own writes to its session on
//!   the way out.
//! - With `--pty` the agent runs on a terminal the shim allocates (it leads
//!   a session of its own with that terminal as its controlling tty) instead
//!   of pipes; its output is the stdout stream, its input stdin.
//!
//! See the library docs for the protocol and the journal.

fn main() {
    std::process::exit(shim::main());
}

mod shim {
    use std::ffi::OsString;
    use std::fs::{self, File};
    use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
    use std::path::PathBuf;
    use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use sys::Conn;

    use workspacer_shim::{
        decode_bytes, encode_bytes, journal, to_line, FromShim, ShimInfo, Stream, ToShim,
        JOURNAL_FILE, LOG_FILE, PREWARM_FILE, PROTOCOL, SHIM_FILE,
    };

    /// Default when the engine passes no `--orphan-secs`.
    const DEFAULT_ORPHAN: Duration = Duration::from_secs(30 * 60);
    /// Default when the engine passes no `--prewarm-secs`: how long an
    /// agent still marked as an unadopted pre-warm may go with no engine
    /// connected. Longer than an engine takes to connect to a shim it just
    /// started (its launch, connect and handshake limits).
    const DEFAULT_PREWARM_WINDOW: Duration = Duration::from_secs(60);
    /// How long the agent gets after an orphan timeout closes its stdin.
    const ORPHAN_GRACE: Duration = Duration::from_secs(3);
    /// Between SIGTERM and SIGKILL.
    const TERM_GRACE: Duration = Duration::from_secs(2);
    /// How long the agent's remaining output may take to drain after it exits.
    const DRAIN_LIMIT: Duration = Duration::from_secs(2);
    /// How long a new engine waits for what the last one sent.
    const LAST_INPUT: Duration = Duration::from_secs(1);
    /// Journal records are chunked below this.
    const CHUNK: usize = 64 * 1024;
    /// A terminal agent's journal is trimmed once it is this long...
    const TRIM_AT: u64 = 8 << 20;
    /// ...to its last records holding this much output (an engine replays
    /// the last 512 KiB; see the engine's `replay_tail`)...
    const TRIM_KEEP: u64 = 1 << 20;
    /// ...or being this long, if most of them are input.
    const TRIM_KEEP_MOST: u64 = 4 << 20;
    /// The trimmed journal until it takes the journal's place.
    const TRIM_FILE: &str = "journal.trim";

    struct Args {
        dir: PathBuf,
        socket: PathBuf,
        orphan: Duration,
        /// See [`DEFAULT_PREWARM_WINDOW`].
        prewarm: Duration,
        pty: Option<(u16, u16)>,
        program: OsString,
        args: Vec<OsString>,
    }

    enum Cli {
        Version,
        Run(Args),
        /// The detached half of `run` where there is no fork (Windows).
        #[cfg_attr(unix, allow(dead_code))]
        Daemon(Args),
    }

    fn parse(mut argv: impl Iterator<Item = OsString>) -> Result<Cli, String> {
        let daemon = match argv.next().as_deref().and_then(|a| a.to_str()) {
            Some("--version") => return Ok(Cli::Version),
            Some("run") => false,
            Some("daemon") => true,
            _ => return Err("usage: wks-shim run --dir <dir> --socket <path> [--orphan-secs <n>] [--prewarm-secs <n>] [--pty <cols>x<rows>] -- <program> [args...]".into()),
        };
        let (mut dir, mut socket, mut orphan, mut pty) = (None, None, DEFAULT_ORPHAN, None);
        let mut prewarm = DEFAULT_PREWARM_WINDOW;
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
                Some("--prewarm-secs") => {
                    let secs = value()?;
                    let secs = secs
                        .to_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or("--prewarm-secs takes a whole number of seconds")?;
                    prewarm = Duration::from_secs(secs);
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
        let args = Args {
            dir: dir.ok_or("--dir is required")?,
            socket: socket.ok_or("--socket is required")?,
            orphan,
            prewarm,
            pty,
            program,
            args: argv.collect(),
        };
        Ok(if daemon {
            Cli::Daemon(args)
        } else {
            Cli::Run(args)
        })
    }

    pub fn main() -> i32 {
        match parse(std::env::args_os().skip(1)) {
            Ok(Cli::Version) => {
                println!("wks-shim {} protocol {PROTOCOL}", env!("CARGO_PKG_VERSION"));
                0
            }
            Ok(Cli::Run(args)) => sys::launch(args),
            Ok(Cli::Daemon(args)) => sys::daemon(args),
            Err(error) => {
                eprintln!("wks-shim: {error}");
                2
            }
        }
    }

    /// Where the daemon logs, once it has one.
    static LOG: OnceLock<Mutex<File>> = OnceLock::new();

    fn open_log(path: &std::path::Path) {
        if let Ok(file) = sys::private_file(fs::OpenOptions::new().create(true).append(true), path)
        {
            let _ = LOG.set(Mutex::new(file));
        }
    }

    fn log(message: std::fmt::Arguments) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        match LOG.get() {
            Some(file) => {
                let mut file = file.lock().unwrap_or_else(|p| p.into_inner());
                let _ = writeln!(file, "{secs} {message}");
            }
            None => eprintln!("{secs} {message}"),
        }
    }

    /// The launcher's exit: the daemon's first line, passed on.
    fn relay_ready(first: &str) -> i32 {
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

    /// Start the shim and report on `ready`, then serve until released.
    fn serve(args: Args, mut ready: impl Write) -> ! {
        let shim = match Shim::start(&args) {
            Ok(shim) => shim,
            Err(error) => {
                let _ = writeln!(ready, "error: {error}");
                let _ = ready.flush();
                let _ = fs::remove_dir_all(&args.dir);
                std::process::exit(1);
            }
        };
        let _ = writeln!(ready, "ready {} {}", shim.shim_pid, shim.child_pid);
        let _ = ready.flush();
        drop(ready);
        open_log(&args.dir.join(LOG_FILE));
        sys::detach_stdio(&args.dir.join(LOG_FILE));
        shim.run()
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
        stream: Conn,
        writer: Option<JoinHandle<()>>,
    }

    struct State {
        journal: File,
        /// The offset the next record gets.
        end: u64,
        /// The offset the journal file starts at: more than 0 once a trim
        /// has cut its front off.
        base: u64,
        /// The oldest record a trim has kept. A trim can put a record of its
        /// own in front of it, at `base`.
        oldest: u64,
        /// Trim a terminal agent's journal once the file is this long.
        trim_at: u64,
        /// A trim is running.
        trimming: bool,
        /// Clients the journal is being replayed to: no trim meanwhile.
        replaying: usize,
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
        /// A write to the agent's stdin went out without its journal record
        /// (see [`FromShim::Welcome`]'s `stdin_unjournaled`).
        stdin_unjournaled: bool,
        /// Something the agent wrote to stdout went out without its journal
        /// record (see [`FromShim::Welcome`]'s `stdout_unjournaled`).
        stdout_unjournaled: bool,
        /// A failed write could not be taken back: the journal may end in
        /// part of a record, so nothing more is appended to it.
        journal_broken: bool,
    }

    struct Shared {
        dir: PathBuf,
        socket: PathBuf,
        shim_pid: u32,
        child_pid: i32,
        /// The agent runs on a terminal (`--pty`).
        terminal: bool,
        orphan: Duration,
        /// See [`DEFAULT_PREWARM_WINDOW`].
        prewarm: Duration,
        /// The agent's process: its terminal, and on Windows its job.
        agent: sys::Agent,
        /// What a client must present in its hello, where the transport is
        /// not private by itself (loopback TCP).
        token: Option<String>,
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
        listener: sys::Listener,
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

    impl Shim {
        fn start(args: &Args) -> io::Result<Self> {
            sys::private_dir(&args.dir)?;
            let (listener, socket, token) = sys::bind(&args.socket)?;
            let journal = sys::private_file(
                fs::OpenOptions::new().create_new(true).append(true),
                &args.dir.join(JOURNAL_FILE),
            )?;

            let shim_pid = std::process::id();
            let (agent, pipes) = sys::spawn(args)?;
            let child_pid = agent.pid() as i32;

            let info = ShimInfo {
                proto: PROTOCOL,
                shim_pid,
                child_pid: child_pid as u32,
                socket: socket.clone(),
                started_at_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                token: token.clone(),
                prewarm: true,
            };
            let tmp = args.dir.join(format!("{SHIM_FILE}.tmp"));
            {
                let mut file = sys::private_file(
                    fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true),
                    &tmp,
                )?;
                file.write_all(&serde_json::to_vec_pretty(&info).map_err(io::Error::other)?)?;
                file.sync_all()?;
            }
            fs::rename(&tmp, args.dir.join(SHIM_FILE))?;

            let shared = Arc::new(Shared {
                dir: args.dir.clone(),
                socket,
                shim_pid,
                child_pid,
                terminal: args.pty.is_some(),
                orphan: args.orphan,
                prewarm: args.prewarm.min(args.orphan),
                agent,
                token,
                state: Mutex::new(State {
                    journal,
                    end: 0,
                    base: 0,
                    oldest: 0,
                    trim_at: TRIM_AT,
                    trimming: false,
                    replaying: 0,
                    client: None,
                    next_client: 0,
                    detached_since: Instant::now(),
                    exit: None,
                    reaped: false,
                    stopping: false,
                    finishing: false,
                    stdin: None,
                    size: args.pty,
                    stdin_unjournaled: false,
                    stdout_unjournaled: false,
                    journal_broken: false,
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
                // An unadopted pre-warm with no engine: one whose engine
                // went is killed as the connection drops, but an engine
                // that died before it ever connected leaves only this.
                if state.client.is_none()
                    && !state.stopping
                    && state.detached_since.elapsed() >= shared.prewarm
                    && shared.dir.join(PREWARM_FILE).exists()
                {
                    drop(state);
                    log(format_args!(
                        "no engine for {:?}; an unadopted pre-warm",
                        shared.prewarm
                    ));
                    kill_unadopted(&shared);
                    state = shared.lock();
                    continue;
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
                    if !kill_unadopted(&shared) {
                        begin_stop(&shared, ORPHAN_GRACE);
                    }
                    state = shared.lock();
                    continue;
                }
                state = shared
                    .changed
                    .wait_timeout(state, Duration::from_secs(1))
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0;
            }
            // A trim still writing would leave its file in the folder being
            // deleted.
            state = shared
                .changed
                .wait_timeout_while(state, Duration::from_secs(2), |state| state.trimming)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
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
            sys::remove_socket(&shared.socket);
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
    ///
    /// A write can land in part before it fails (a full disk): the file is
    /// cut back to the last whole record, or every later record would be
    /// read from the wrong offset. If even that fails the journal is given
    /// up: nothing more is appended, and both directions are reported as
    /// incomplete to every later client.
    fn append(state: &mut State, stream: Stream, data: &[u8]) -> io::Result<u64> {
        let at = state.end;
        if state.journal_broken {
            return Err(io::Error::other(
                "the journal was given up after a failed write",
            ));
        }
        let mut record = Vec::with_capacity(journal::HEADER + data.len());
        record.extend_from_slice(&journal::header(stream, data.len()));
        record.extend_from_slice(data);
        if let Err(error) = write_record(&mut state.journal, &record) {
            if state.journal.set_len(at - state.base).is_err() {
                give_up_journal(state);
            }
            return Err(error);
        }
        state.end += record.len() as u64;
        Ok(at)
    }

    fn give_up_journal(state: &mut State) {
        state.journal_broken = true;
        state.stdin_unjournaled = true;
        state.stdout_unjournaled = true;
    }

    /// Start a trim of a terminal agent's journal if it has grown enough.
    /// Never for any other agent: its journal is a protocol record, which a
    /// later engine needs from the first line.
    fn trim_if_due(shared: &Arc<Shared>, state: &mut State) {
        if !shared.terminal
            || state.end - state.base < state.trim_at
            || state.trimming
            || state.replaying > 0
            || state.journal_broken
            || state.finishing
        {
            return;
        }
        state.trimming = true;
        let owned = shared.clone();
        // On a thread of its own, so the agent's output does not wait.
        let started = std::thread::Builder::new().spawn(move || {
            let result = trim(&owned);
            let _ = fs::remove_file(owned.dir.join(TRIM_FILE));
            let mut state = owned.lock();
            trim_ended(&mut state, result);
            owned.changed.notify_all();
        });
        if let Err(error) = started {
            trim_ended(state, Err(error));
        }
    }

    /// A trim that failed is tried again once the journal has grown as much
    /// again; one a replay stopped, as soon as that is over.
    fn trim_ended(state: &mut State, result: io::Result<bool>) {
        state.trimming = false;
        match result {
            Ok(true) => {
                state.trim_at = TRIM_AT.max(state.end - state.base + TRIM_AT / 2);
            }
            Ok(false) => {}
            Err(error) => {
                state.trim_at = state.end - state.base + TRIM_AT;
                log(format_args!("could not trim the journal: {error}"));
            }
        }
    }

    /// Cut the front off the journal: copy what is kept to a new file and
    /// rename that over the journal, so a shim that dies at any point leaves
    /// one whole journal or the other. Offsets go on as if nothing had been
    /// cut. The state is locked only to copy what arrived meanwhile and to
    /// swap the files. False if a client is being replayed to by then.
    fn trim(shared: &Shared) -> io::Result<bool> {
        let (base, end) = {
            let state = shared.lock();
            (state.base, state.end)
        };
        let path = shared.dir.join(JOURNAL_FILE);
        let new_path = shared.dir.join(TRIM_FILE);
        // Records are only ever added past `end`, and no other trim runs, so
        // reading up to it needs no lock.
        let mut old = File::open(&path)?;
        let plan = {
            let input = BufReader::with_capacity(CHUNK, &old);
            let mut reader = journal::Reader::new(input, base, end);
            journal::plan_trim(&mut reader, TRIM_KEEP, TRIM_KEEP_MOST)?
        };
        let lead = plan.lead.len() as u64;
        if plan.start <= base + lead {
            return Err(io::Error::other("it is all still needed"));
        }
        match fs::remove_file(&new_path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut new = sys::private_file(
            fs::OpenOptions::new().create_new(true).append(true),
            &new_path,
        )?;
        new.write_all(&plan.lead)?;
        old.seek(SeekFrom::Start(plan.start - base))?;
        copy_exactly(&old, &mut new, end - plan.start)?;
        // Again for what came meanwhile, so little is left for the lock.
        let so_far = shared.lock().end;
        copy_exactly(&old, &mut new, so_far - end)?;

        let mut state = shared.lock();
        if state.replaying > 0 || state.journal_broken {
            return Ok(false);
        }
        copy_exactly(&old, &mut new, state.end - so_far)?;
        // Windows does not replace a file that is open, so both handles on
        // the old one go first. Elsewhere one stays until the lock is gone:
        // closing the last frees the old file, which takes a while.
        #[cfg(windows)]
        drop(old);
        drop(std::mem::replace(&mut state.journal, new));
        if let Err(error) = replace_journal(&new_path, &path) {
            match sys::private_file(fs::OpenOptions::new().append(true), &path) {
                Ok(journal) => state.journal = journal,
                Err(_) => give_up_journal(&mut state),
            }
            return Err(error);
        }
        state.base = plan.start - lead;
        state.oldest = plan.start;
        drop(state);
        #[cfg(not(windows))]
        drop(old);
        Ok(true)
    }

    fn copy_exactly(from: &File, to: &mut File, len: u64) -> io::Result<()> {
        if io::copy(&mut from.take(len), to)? == len {
            Ok(())
        } else {
            Err(io::ErrorKind::UnexpectedEof.into())
        }
    }

    /// In a debug build a test can have this fail (`WKS_SHIM_TEST_FAIL_TRIM`).
    fn replace_journal(new: &std::path::Path, journal: &std::path::Path) -> io::Result<()> {
        #[cfg(debug_assertions)]
        if std::env::var_os("WKS_SHIM_TEST_FAIL_TRIM").is_some() {
            return Err(io::Error::other("a test asked for it"));
        }
        fs::rename(new, journal)
    }

    /// A client being replayed to; keeps the journal as it is until dropped.
    /// Not to be dropped with the state locked.
    struct Replaying<'a>(&'a Shared);

    impl Drop for Replaying<'_> {
        fn drop(&mut self) {
            self.0.lock().replaying -= 1;
        }
    }

    /// Write one journal record.
    #[cfg(not(debug_assertions))]
    fn write_record(journal: &mut File, record: &[u8]) -> io::Result<()> {
        journal.write_all(record)
    }

    /// Write one journal record. In a debug build a test can have a record
    /// holding the bytes of `WKS_SHIM_TEST_FAIL_APPEND` land half written
    /// and fail as a full disk would.
    #[cfg(debug_assertions)]
    fn write_record(journal: &mut File, record: &[u8]) -> io::Result<()> {
        if let Ok(marker) = std::env::var("WKS_SHIM_TEST_FAIL_APPEND") {
            let marker = marker.as_bytes();
            if !marker.is_empty() && record.windows(marker.len()).any(|w| w == marker) {
                journal.write_all(&record[..record.len() / 2])?;
                return Err(io::Error::from_raw_os_error(28));
            }
        }
        journal.write_all(record)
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
                        // Still forwarded live; a later replay will miss it,
                        // and a later engine must be told so: an answer the
                        // agent gave may be what is missing.
                        if stream == Stream::Stdout {
                            state.stdout_unjournaled = true;
                        }
                        log(format_args!("journal write failed: {error}"));
                        state.end
                    }
                };
                trim_if_due(&shared, &mut state);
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
        let status = sys::wait_agent(&shared);
        // Whatever the agent started goes with it.
        sys::after_exit(&shared);
        let deadline = Instant::now() + DRAIN_LIMIT;
        for reader in readers {
            join_within(reader, deadline.saturating_duration_since(Instant::now()));
        }
        let mut state = shared.lock();
        let exit = sys::reap(&shared, status);
        state.reaped = true;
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
            sys::terminate(&shared);
            if wait_exit(&shared, TERM_GRACE) {
                return;
            }
            sys::kill(&shared);
        });
    }

    fn send(stream: &mut Conn, message: &FromShim) -> io::Result<()> {
        stream.write_all(&to_line(message))
    }

    /// Replay records `[from, end)` straight onto the connection.
    fn replay(stream: &mut Conn, reader: &mut journal::Reader<BufReader<File>>) -> io::Result<()> {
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

    fn serve_client(shared: Arc<Shared>, stream: Conn) {
        if let Err(error) = serve_client_inner(&shared, stream) {
            log(format_args!("client ended: {error}"));
        }
    }

    fn serve_client_inner(shared: &Arc<Shared>, mut stream: Conn) -> io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?);
        let mut first = String::new();
        lines.read_line(&mut first)?;
        let from = match serde_json::from_str::<ToShim>(first.trim()) {
            Ok(ToShim::Hello { token, .. }) if token != shared.token => {
                send(
                    &mut stream,
                    &FromShim::Error {
                        message: "not authorized".into(),
                    },
                )?;
                return Err(io::Error::other("bad token"));
            }
            Ok(ToShim::Hello { proto, from, .. }) if proto == PROTOCOL => from,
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
        let (id, from, base, end, size, stdin_unjournaled, stdout_unjournaled) = {
            let mut state = shared.lock();
            state.next_client += 1;
            let id = state.next_client;
            state.replaying += 1;
            // An engine that was killed may have sent the agent something just
            // before: this one is told of it, and nothing comes in after that.
            if let Some(old) = &state.client {
                let _ = old.stream.shutdown(std::net::Shutdown::Write);
            }
            let waited = (shared.changed)
                .wait_timeout_while(state, LAST_INPUT, |state| state.client.is_some());
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
            if let Some(old) = state.client.take() {
                let _ = old.stream.shutdown(std::net::Shutdown::Both);
            }
            (
                id,
                // Trimmed since: everything there is.
                if from < state.oldest {
                    state.base
                } else {
                    from
                },
                state.base,
                state.end,
                state.size,
                state.stdin_unjournaled,
                state.stdout_unjournaled,
            )
        };
        let replaying = Replaying(shared);
        send(
            &mut stream,
            &FromShim::Welcome {
                proto: PROTOCOL,
                shim_pid: shared.shim_pid,
                child_pid: shared.child_pid as u32,
                end,
                size: size.map(|(cols, rows)| [cols, rows]),
                stdin_unjournaled,
                stdout_unjournaled,
                engines: id,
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
        file.seek(SeekFrom::Start(from - base))?;
        let mut reader = journal::Reader::new(BufReader::new(file), from, end);
        replay(&mut stream, &mut reader)?;
        // Phase two, under the lock: whatever arrived meanwhile, then live.
        {
            let mut state = shared.lock();
            if state.next_client != id {
                // A newer client arrived during phase one; it takes over.
                return Ok(());
            }
            let mut tail = journal::Reader::new(reader_into_inner(reader, base)?, end, state.end);
            replay(&mut stream, &mut tail)?;
            send(
                &mut stream,
                &FromShim::Live {
                    at: state.end,
                    stdin_unjournaled: state.stdin_unjournaled,
                    stdout_unjournaled: state.stdout_unjournaled,
                },
            )?;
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
        drop(replaying);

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
                    if state.client.as_ref().is_none_or(|client| client.id != id) {
                        continue; // Another engine drives the agent by now.
                    }
                    let Some(stdin) = state.stdin.clone() else {
                        continue;
                    };
                    if let Err(error) = append(&mut state, Stream::Stdin, &data) {
                        // The agent still gets it: a later engine must be
                        // told its replay of what was sent is incomplete.
                        state.stdin_unjournaled = true;
                        log(format_args!("journal write failed: {error}"));
                    }
                    trim_if_due(shared, &mut state);
                    let _ = stdin.send(StdinOp::Write(data));
                }
                ToShim::CloseStdin => {
                    if let Some(stdin) = shared.lock().stdin.take() {
                        let _ = stdin.send(StdinOp::Close);
                    }
                }
                ToShim::Stop { grace_ms } => begin_stop(shared, Duration::from_millis(grace_ms)),
                ToShim::Resize { cols, rows } => sys::resize(shared, cols, rows),
                ToShim::Signal { signal } => sys::signal(shared, signal),
                ToShim::Hello { .. } => log(format_args!("ignoring a repeated hello")),
            }
        };
        let mut state = shared.lock();
        if state.client.as_ref().is_some_and(|client| client.id == id) {
            state.client = None;
            state.detached_since = Instant::now();
            shared.changed.notify_all();
            let is_followed = state.replaying > 0;
            drop(state);
            if !is_followed {
                kill_unadopted(shared);
            }
        }
        result
    }

    /// An agent still marked as an unadopted pre-warm ([`PREWARM_FILE`]) is
    /// killed outright and the shim finishes. Returns whether it was one.
    /// Killed, not wound down: a CLI that exits on its own (stdin closed,
    /// SIGTERM) writes a record to its session's transcript, and this one
    /// never took a turn.
    fn kill_unadopted(shared: &Arc<Shared>) -> bool {
        if !shared.dir.join(PREWARM_FILE).exists() {
            return false;
        }
        log(format_args!(
            "an unadopted pre-warm lost its engine; killing the agent"
        ));
        sys::kill(shared);
        begin_stop(shared, Duration::ZERO);
        true
    }

    /// The phase-one reader's file, positioned right after its last record.
    /// `base` is the offset the file starts at.
    fn reader_into_inner(
        reader: journal::Reader<BufReader<File>>,
        base: u64,
    ) -> io::Result<BufReader<File>> {
        let offset = reader.offset();
        let mut file = reader_file(reader);
        file.seek(SeekFrom::Start(offset - base))?;
        Ok(BufReader::new(file))
    }

    fn reader_file(reader: journal::Reader<BufReader<File>>) -> File {
        reader.into_inner().into_inner()
    }

    /// Unix: a socket file the shim alone can open, fork to daemonize,
    /// process groups and signals, `openpty`.
    #[cfg(unix)]
    mod sys {
        use std::fs::{self, DirBuilder, File, OpenOptions};
        use std::io::{self, Read};
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
        use std::os::unix::net::UnixListener;
        use std::os::unix::process::CommandExt;
        use std::path::{Path, PathBuf};
        use std::process::{Command, Stdio};

        use super::{Args, Pipes, Shared};

        pub type Conn = std::os::unix::net::UnixStream;
        pub type Listener = UnixListener;

        /// The agent, and its terminal's master when it runs on one (for
        /// resizing and finding its foreground job).
        pub struct Agent {
            pid: i32,
            master: Option<File>,
        }

        impl Agent {
            pub fn pid(&self) -> u32 {
                self.pid as u32
            }
        }

        pub fn private_dir(path: &Path) -> io::Result<()> {
            DirBuilder::new().recursive(true).mode(0o700).create(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        }

        pub fn private_file(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
            options.mode(0o600).open(path)
        }

        /// Listen on `socket`. Returns what clients connect to (the same
        /// path) and no token: only this user can open the socket.
        pub fn bind(socket: &Path) -> io::Result<(Listener, PathBuf, Option<String>)> {
            if let Some(parent) = socket.parent() {
                DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
            }
            match fs::symlink_metadata(socket) {
                Ok(meta) if meta.file_type().is_socket() => fs::remove_file(socket)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "socket path exists and is not a socket",
                    ))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let listener = UnixListener::bind(socket)?;
            fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
            Ok((listener, socket.to_path_buf(), None))
        }

        pub fn remove_socket(socket: &Path) {
            let _ = fs::remove_file(socket);
        }

        /// Fork; the parent relays the daemon's first line and exits.
        pub fn launch(args: Args) -> i32 {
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
                    // A session of its own: no terminal, and no signal the
                    // engine's process group or session receives reaches it.
                    unsafe { libc::setsid() };
                    super::serve(args, ready)
                }
                _ => {
                    unsafe { libc::close(write_end) };
                    let mut first = String::new();
                    let mut pipe = unsafe { File::from_raw_fd(read_end) };
                    let _ = pipe.read_to_string(&mut first);
                    super::relay_ready(&first)
                }
            }
        }

        pub fn daemon(_args: Args) -> i32 {
            eprintln!("wks-shim: `daemon` is for platforms without fork");
            2
        }

        /// Standard input from /dev/null; output and error to the log.
        pub fn detach_stdio(log: &Path) {
            let null = OpenOptions::new().read(true).open("/dev/null");
            let log = OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(log);
            // SAFETY: dup2 onto the standard descriptors; the sources stay
            // open for the duration of the calls.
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
            // (`null_mut` for termios: Linux takes `*const`, macOS `*mut`.)
            let result = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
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

        /// Start the agent: on pipes, or on a terminal of its own.
        pub fn spawn(args: &Args) -> io::Result<(Agent, Pipes)> {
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
            let pid = child.id() as i32;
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
            Ok((
                Agent {
                    pid,
                    master: terminal,
                },
                pipes,
            ))
        }

        /// Block until the agent has exited, without reaping it: the
        /// unreaped agent pins its group id for the teardown that follows.
        pub fn wait_agent(shared: &Shared) -> Option<i32> {
            let pid = shared.agent.pid;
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
                    return None;
                }
            }
        }

        /// The rest of the agent's group goes with it.
        pub fn after_exit(shared: &Shared) {
            let state = shared.lock();
            if !state.reaped {
                unsafe { libc::killpg(shared.agent.pid, libc::SIGKILL) };
            }
        }

        /// Collect the agent: `(exit code, signal)`.
        pub fn reap(shared: &Shared, _status: Option<i32>) -> (Option<i32>, Option<i32>) {
            let pid = shared.agent.pid;
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(pid, &mut status, 0) } == pid;
            if !reaped {
                (None, None)
            } else if libc::WIFEXITED(status) {
                (Some(libc::WEXITSTATUS(status)), None)
            } else if libc::WIFSIGNALED(status) {
                (None, Some(libc::WTERMSIG(status)))
            } else {
                (None, None)
            }
        }

        pub fn terminate(shared: &Shared) {
            signal(shared, libc::SIGTERM);
        }

        pub fn kill(shared: &Shared) {
            signal(shared, libc::SIGKILL);
        }

        pub fn signal(shared: &Shared, signal: i32) {
            let state = shared.lock();
            if !state.reaped {
                unsafe { libc::killpg(shared.agent.pid, signal) };
                // A terminal agent's foreground job may be a group of its own
                // (a shell job, a TUI's child); it is in the agent's session.
                if let Some(job) = foreground_job(&shared.agent) {
                    unsafe { libc::killpg(job, signal) };
                }
            }
        }

        /// The terminal's foreground process group, when it belongs to the
        /// agent's session and is not the agent's own group.
        fn foreground_job(agent: &Agent) -> Option<libc::pid_t> {
            let master = agent.master.as_ref()?.as_raw_fd();
            let job = unsafe { libc::tcgetpgrp(master) };
            let session = unsafe { libc::getsid(job) };
            (job > 0 && job != agent.pid && session == agent.pid).then_some(job)
        }

        /// Set a terminal agent's window size, and make sure its foreground
        /// job hears about it even when the size did not change (a redraw).
        pub fn resize(shared: &Shared, cols: u16, rows: u16) {
            let Some(master) = shared.agent.master.as_ref() else {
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
    }

    /// Windows: loopback TCP guarded by a token, a re-executed detached
    /// daemon instead of fork, a kill-on-close job instead of a process
    /// group, and ConPTY for terminal agents.
    #[cfg(windows)]
    mod sys {
        use std::ffi::{OsStr, OsString};
        use std::fs::{self, File, OpenOptions};
        use std::hash::{BuildHasher, Hasher};
        use std::io::{self, BufRead, BufReader};
        use std::net::{Ipv4Addr, TcpListener, TcpStream};
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::{
            AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle, RawHandle,
        };
        use std::os::windows::process::CommandExt;
        use std::path::{Path, PathBuf};
        use std::process::{Command, Stdio};
        use std::sync::Mutex;

        use windows_sys::Win32::Foundation::{
            GetLastError, SetHandleInformation, ERROR_ACCESS_DENIED, ERROR_NO_MORE_FILES, HANDLE,
            HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        };
        use windows_sys::Win32::System::Console::{
            ClosePseudoConsole, CreatePseudoConsole, GetStdHandle, ResizePseudoConsole,
            SetStdHandle, COORD, HPCON, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        };
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Pipes::CreatePipe;
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
            GetProcessIdOfThread, InitializeProcThreadAttributeList, OpenThread, ResumeThread,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
            CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS,
            EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
            THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
        };

        use super::{Args, Pipes, Shared, StdinOp};

        pub type Conn = TcpStream;
        pub type Listener = TcpListener;

        /// The exit code a job termination leaves.
        const KILLED: u32 = 1;
        const SIGINT: i32 = 2;
        const SIGKILL: i32 = 9;
        const SIGTERM: i32 = 15;

        /// The agent, the job that holds it and everything it starts, and
        /// its pseudo console when it runs on one.
        pub struct Agent {
            pid: u32,
            process: OwnedHandle,
            job: OwnedHandle,
            /// Closed once the agent is gone, so its output reaches EOF.
            console: Mutex<Option<isize>>,
        }

        impl Agent {
            pub fn pid(&self) -> u32 {
                self.pid
            }
        }

        fn last_error() -> io::Error {
            io::Error::last_os_error()
        }

        fn check(ok: i32) -> io::Result<()> {
            if ok == 0 {
                Err(last_error())
            } else {
                Ok(())
            }
        }

        fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                Err(last_error())
            } else {
                // SAFETY: a fresh handle the caller just received.
                Ok(unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) })
            }
        }

        /// The state lives in the user's own profile, whose ACL already
        /// keeps other users out.
        pub fn private_dir(path: &Path) -> io::Result<()> {
            fs::create_dir_all(path)
        }

        pub fn private_file(options: &mut OpenOptions, path: &Path) -> io::Result<File> {
            options.open(path)
        }

        /// 128 unguessable bits from std's per-process random hash keys.
        fn token() -> String {
            let state = std::collections::hash_map::RandomState::new();
            let mut out = String::with_capacity(32);
            for salt in [0x5a17u64, 0x0b5e] {
                let mut hasher = state.build_hasher();
                hasher.write_u64(salt);
                hasher.write_u32(std::process::id());
                if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                {
                    hasher.write_u128(now.as_nanos());
                }
                out.push_str(&format!("{:016x}", hasher.finish()));
            }
            out
        }

        /// Listen on a loopback port. Any local user could connect, so a
        /// client must name the token, kept in the user-private state.
        /// Returns the address clients connect to, in place of a path.
        pub fn bind(_socket: &Path) -> io::Result<(Listener, PathBuf, Option<String>)> {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let address = listener.local_addr()?.to_string();
            Ok((listener, PathBuf::from(address), Some(token())))
        }

        pub fn remove_socket(_socket: &Path) {}

        /// Start this binary again as `daemon`, out of the engine's console,
        /// process group and (where allowed) job, and relay its first line.
        pub fn launch(_args: Args) -> i32 {
            let exe = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(error) => {
                    eprintln!("wks-shim: {error}");
                    return 1;
                }
            };
            let mut argv: Vec<OsString> = std::env::args_os().skip(1).collect();
            match argv.iter().position(|arg| arg == "run") {
                Some(at) => argv[at] = "daemon".into(),
                None => {
                    eprintln!("wks-shim: no `run` to relaunch");
                    return 2;
                }
            }
            keep_stdio_private();
            let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
            let spawn = |flags: u32| {
                Command::new(&exe)
                    .args(&argv)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .creation_flags(flags)
                    .spawn()
            };
            // Out of the engine's job, so closing it does not take the shim
            // with it; a job that forbids breakaway leaves only the retry.
            let child = match spawn(base | CREATE_BREAKAWAY_FROM_JOB) {
                Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                    spawn(base)
                }
                other => other,
            };
            let mut child = match child {
                Ok(child) => child,
                Err(error) => {
                    eprintln!("wks-shim: starting the daemon: {error}");
                    return 1;
                }
            };
            // One line only: the agent may hold an inherited copy of the
            // pipe, so EOF can come late.
            let mut first = String::new();
            if let Some(stdout) = child.stdout.take() {
                let _ = BufReader::new(stdout).read_line(&mut first);
            }
            super::relay_ready(&first)
        }

        /// Keep this process's standard handles out of every child. Windows
        /// hands a child every inheritable handle, not just the ones it is
        /// given as stdio: the launcher's would keep the engine's output
        /// pipes open for the daemon's whole life (the engine waits for their
        /// EOF), and the daemon's would reach the agent.
        fn keep_stdio_private() {
            for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                // SAFETY: the standard handles belong to this process.
                unsafe {
                    let handle = GetStdHandle(which);
                    if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                        SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                    }
                }
            }
        }

        /// The relaunched shim: nothing it holds now may reach the agent.
        pub fn daemon(args: Args) -> i32 {
            keep_stdio_private();
            super::serve(args, io::stdout())
        }

        /// Standard output and error go to the log; the launcher's pipe closes.
        pub fn detach_stdio(log: &Path) {
            let Ok(file) = OpenOptions::new().create(true).append(true).open(log) else {
                return;
            };
            let handle = file.into_raw_handle() as HANDLE;
            // SAFETY: the log handle is leaked on purpose: it stays the
            // standard handle for the life of the process.
            unsafe {
                for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                    let previous = GetStdHandle(which);
                    SetStdHandle(which, handle);
                    if !previous.is_null() && previous != INVALID_HANDLE_VALUE {
                        drop(OwnedHandle::from_raw_handle(previous as RawHandle));
                    }
                }
            }
        }

        /// A job that kills everything in it once the shim (its only handle
        /// holder) is gone.
        fn new_job() -> io::Result<OwnedHandle> {
            // SAFETY: null attributes and name are allowed.
            let job = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            check(unsafe {
                SetInformationJobObject(
                    job.as_raw_handle() as HANDLE,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32,
                )
            })?;
            Ok(job)
        }

        /// Resume a suspended child's only thread, found by snapshot (std
        /// does not hand out the thread handle).
        fn resume_initial_thread(process: HANDLE, pid: u32) -> io::Result<()> {
            let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
            let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            let mut present =
                unsafe { Thread32First(snapshot.as_raw_handle() as HANDLE, &mut entry) };
            let mut threads = Vec::new();
            while present != 0 {
                if entry.th32OwnerProcessID == pid {
                    threads.push(owned(unsafe {
                        OpenThread(
                            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                            0,
                            entry.th32ThreadID,
                        )
                    })?);
                }
                entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
                present = unsafe { Thread32Next(snapshot.as_raw_handle() as HANDLE, &mut entry) };
            }
            if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
                return Err(last_error());
            }
            let [thread] = threads.as_slice() else {
                return Err(io::Error::other("suspended agent has more than one thread"));
            };
            let thread = thread.as_raw_handle() as HANDLE;
            // A recycled id cannot pass both: the process handle never
            // retargets, and the thread handle is already open.
            if unsafe { GetProcessIdOfThread(thread) } != pid
                || unsafe { WaitForSingleObject(process, 0) } != WAIT_TIMEOUT
            {
                return Err(io::Error::other("suspended agent changed before resume"));
            }
            if unsafe { ResumeThread(thread) } == u32::MAX {
                return Err(last_error());
            }
            Ok(())
        }

        /// Start the agent suspended, put it in its job, then let it run:
        /// nothing it starts can escape the job.
        pub fn spawn(args: &Args) -> io::Result<(Agent, Pipes)> {
            let job = new_job()?;
            match args.pty {
                Some((cols, rows)) => spawn_console(args, job, cols, rows),
                None => spawn_pipes(args, job),
            }
        }

        fn spawn_pipes(args: &Args, job: OwnedHandle) -> io::Result<(Agent, Pipes)> {
            let mut child = Command::new(&args.program)
                .args(&args.args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
                .spawn()?;
            let pid = child.id();
            let process = child.as_raw_handle() as HANDLE;
            let started =
                check(unsafe { AssignProcessToJobObject(job.as_raw_handle() as HANDLE, process) })
                    .and_then(|()| resume_initial_thread(process, pid));
            if let Err(error) = started {
                unsafe { TerminateProcess(process, KILLED) };
                let _ = child.wait();
                return Err(error);
            }
            let pipes = Pipes {
                stdin: Box::new(child.stdin.take().expect("piped stdin")),
                stdout: Box::new(child.stdout.take().expect("piped stdout")),
                stderr: Some(Box::new(child.stderr.take().expect("piped stderr"))),
            };
            // SAFETY: the child's handle, now ours alone.
            let process = unsafe { OwnedHandle::from_raw_handle(child.into_raw_handle()) };
            Ok((
                Agent {
                    pid,
                    process,
                    job,
                    console: Mutex::new(None),
                },
                pipes,
            ))
        }

        fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
            let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
            check(unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) })?;
            Ok((owned(read)?, owned(write)?))
        }

        fn wide(text: &OsStr) -> Vec<u16> {
            text.encode_wide().chain(std::iter::once(0)).collect()
        }

        /// Quote one argument the way the C runtime splits a command line.
        fn quote(arg: &OsStr, out: &mut Vec<u16>) {
            let units: Vec<u16> = arg.encode_wide().collect();
            let plain = !units.is_empty()
                && !units
                    .iter()
                    .any(|&u| u == b' ' as u16 || u == b'\t' as u16 || u == b'"' as u16);
            if plain {
                out.extend_from_slice(&units);
                return;
            }
            out.push(b'"' as u16);
            let mut backslashes = 0;
            for &unit in &units {
                if unit == b'\\' as u16 {
                    backslashes += 1;
                } else {
                    if unit == b'"' as u16 {
                        out.extend(std::iter::repeat_n(b'\\' as u16, backslashes + 1));
                    }
                    backslashes = 0;
                }
                out.push(unit);
            }
            out.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
            out.push(b'"' as u16);
        }

        /// The program CreateProcess should run: a path search with PATHEXT,
        /// as std's Command does, since CreateProcess itself only tries .exe.
        fn resolve(program: &OsStr) -> PathBuf {
            let path = Path::new(program);
            if path.components().count() > 1 || (path.extension().is_some() && path.is_file()) {
                return path.to_path_buf();
            }
            let exts: Vec<OsString> = std::env::var_os("PATHEXT")
                .map(|v| {
                    v.to_string_lossy()
                        .split(';')
                        .filter(|e| !e.is_empty())
                        .map(OsString::from)
                        .collect()
                })
                .unwrap_or_else(|| {
                    vec![".COM".into(), ".EXE".into(), ".BAT".into(), ".CMD".into()]
                });
            let search = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::env::current_dir()
                .into_iter()
                .chain(std::env::split_paths(&search));
            for dir in dirs {
                let bare = dir.join(path);
                if path.extension().is_some() && bare.is_file() {
                    return bare;
                }
                for ext in &exts {
                    let mut name = bare.clone().into_os_string();
                    name.push(ext);
                    let candidate = PathBuf::from(name);
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
            path.to_path_buf()
        }

        /// The command line: batch files go through `cmd.exe /c`.
        fn command_line(args: &Args) -> (Option<Vec<u16>>, Vec<u16>) {
            let program = resolve(&args.program);
            let batch = program
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"));
            let mut line = Vec::new();
            quote(program.as_os_str(), &mut line);
            for arg in &args.args {
                line.push(b' ' as u16);
                quote(arg, &mut line);
            }
            if batch {
                let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
                let mut full: Vec<u16> = OsStr::new("cmd.exe /d /s /c \"").encode_wide().collect();
                full.extend_from_slice(&line);
                full.push(b'"' as u16);
                full.push(0);
                (Some(wide(&comspec)), full)
            } else {
                line.push(0);
                (Some(wide(program.as_os_str())), line)
            }
        }

        fn spawn_console(
            args: &Args,
            job: OwnedHandle,
            cols: u16,
            rows: u16,
        ) -> io::Result<(Agent, Pipes)> {
            let (input_read, input_write) = pipe()?;
            let (output_read, output_write) = pipe()?;
            let mut console: HPCON = 0;
            let size = COORD {
                X: cols as i16,
                Y: rows as i16,
            };
            let result = unsafe {
                CreatePseudoConsole(
                    size,
                    input_read.as_raw_handle() as HANDLE,
                    output_write.as_raw_handle() as HANDLE,
                    0,
                    &mut console,
                )
            };
            if result < 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            // The console holds its own copies now.
            drop(input_read);
            drop(output_write);
            let started = start_on_console(args, &job, console);
            let (pid, process) = match started {
                Ok(started) => started,
                Err(error) => {
                    unsafe { ClosePseudoConsole(console) };
                    return Err(error);
                }
            };
            let pipes = Pipes {
                stdin: Box::new(File::from(input_write)),
                stdout: Box::new(File::from(output_read)),
                stderr: None,
            };
            Ok((
                Agent {
                    pid,
                    process,
                    job,
                    console: Mutex::new(Some(console)),
                },
                pipes,
            ))
        }

        fn start_on_console(
            args: &Args,
            job: &OwnedHandle,
            console: HPCON,
        ) -> io::Result<(u32, OwnedHandle)> {
            let mut size = 0usize;
            unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
            // usize-aligned storage for the opaque list.
            let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
            let list = storage.as_mut_ptr().cast();
            check(unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) })?;
            struct List(*mut core::ffi::c_void);
            impl Drop for List {
                fn drop(&mut self) {
                    unsafe { DeleteProcThreadAttributeList(self.0) };
                }
            }
            let _list = List(list);
            // The value is the console handle itself, not a pointer to it.
            check(unsafe {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                    console as *const core::ffi::c_void,
                    std::mem::size_of::<HPCON>(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            })?;
            let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            // No standard handles of the shim's: the console provides them.
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            startup.lpAttributeList = list;
            let (application, mut line) = command_line(args);
            let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
            check(unsafe {
                CreateProcessW(
                    application
                        .as_ref()
                        .map_or(std::ptr::null(), |a| a.as_ptr()),
                    line.as_mut_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                    std::ptr::null(),
                    std::ptr::null(),
                    &startup.StartupInfo,
                    &mut info,
                )
            })?;
            let process = owned(info.hProcess)?;
            let thread = owned(info.hThread)?;
            let started = check(unsafe {
                AssignProcessToJobObject(job.as_raw_handle() as HANDLE, info.hProcess)
            })
            .and_then(|()| {
                if unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) } == u32::MAX {
                    Err(last_error())
                } else {
                    Ok(())
                }
            });
            if let Err(error) = started {
                unsafe {
                    TerminateProcess(info.hProcess, KILLED);
                    WaitForSingleObject(info.hProcess, 2000);
                }
                return Err(error);
            }
            Ok((info.dwProcessId, process))
        }

        /// Block until the agent has exited; its exit code.
        pub fn wait_agent(shared: &Shared) -> Option<i32> {
            let process = shared.agent.process.as_raw_handle() as HANDLE;
            if unsafe { WaitForSingleObject(process, INFINITE) } != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            (unsafe { GetExitCodeProcess(process, &mut code) } != 0).then_some(code as i32)
        }

        /// Whatever the agent started goes with it, and its console closes
        /// so the output reader sees the end.
        pub fn after_exit(shared: &Shared) {
            unsafe { TerminateJobObject(shared.agent.job.as_raw_handle() as HANDLE, KILLED) };
            let console = shared
                .agent
                .console
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
            if let Some(console) = console {
                // Blocks until the console's last output is read: the
                // readers are still running.
                unsafe { ClosePseudoConsole(console) };
            }
        }

        /// Windows has no signals: the exit code is all there is. The
        /// process handle keeps the id from being reused, so this is free.
        pub fn reap(_shared: &Shared, status: Option<i32>) -> (Option<i32>, Option<i32>) {
            (status, None)
        }

        pub fn terminate(shared: &Shared) {
            kill(shared);
        }

        pub fn kill(shared: &Shared) {
            unsafe { TerminateJobObject(shared.agent.job.as_raw_handle() as HANDLE, KILLED) };
        }

        /// SIGTERM and SIGKILL end the job; SIGINT on a terminal is the
        /// Ctrl-C the console turns into a control event; the rest have no
        /// Windows meaning.
        pub fn signal(shared: &Shared, signal: i32) {
            match signal {
                SIGTERM | SIGKILL => kill(shared),
                SIGINT if shared.agent.console.lock().is_ok_and(|c| c.is_some()) => {
                    if let Some(stdin) = shared.lock().stdin.clone() {
                        let _ = stdin.send(StdinOp::Write(vec![0x03]));
                    }
                }
                _ => {}
            }
        }

        pub fn resize(shared: &Shared, cols: u16, rows: u16) {
            let console = shared
                .agent
                .console
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let Some(console) = *console else {
                return;
            };
            let size = COORD {
                X: cols as i16,
                Y: rows as i16,
            };
            unsafe { ResizePseudoConsole(console, size) };
            shared.lock().size = Some((cols, rows));
        }
    }
}
