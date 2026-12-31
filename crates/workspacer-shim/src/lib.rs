//! The agent shim's wire protocol and journal format.
//!
//! An agent shim (`wks-shim`) is a small process that owns ONE agent's stdio
//! (stdin, stdout, stderr pipes) instead of the engine owning it directly. The
//! engine talks to the shim over a local socket. Because the agent is the
//! shim's child, not the engine's, the engine can exit (an update, a restart,
//! a crash) and a new engine can reconnect without the agent noticing.
//!
//! Everything that crosses the agent's pipes, in both directions, is appended
//! to an on-disk journal in the order the shim saw it. A reconnecting engine
//! asks for the journal from an offset (normally 0) and replays it to rebuild
//! what it held only in memory: the session's mode, its parked approvals, the
//! control requests it was waiting on. Stdin records are journalled too, so a
//! replay can tell which of the agent's requests were already answered.
//!
//! The protocol is newline-delimited JSON, one message per line. Byte payloads
//! are base64. Both sides check [`PROTOCOL`] in the handshake; an engine that
//! does not speak a shim's version must leave it alone (the shim then stops
//! its agent once its orphan timeout passes) rather than guess.
//!
//! State directory layout (`<state root>/<entry>/`), all owner-only:
//! - [`JOURNAL_FILE`]: the journal (see [`journal`]).
//! - [`SHIM_FILE`]: [`ShimInfo`], written by the shim once it is serving.
//! - [`ENGINE_FILE`]: opaque JSON the engine wrote before starting the shim:
//!   everything it needs to drive the agent again after a restart.
//! - [`LOG_FILE`]: the shim's own diagnostics.
//! - [`PREWARM_FILE`]: present while the agent is a pre-warm no engine has
//!   adopted yet (an empty file the engine writes before starting the shim
//!   and removes once it adopts the agent). While it is there, losing the
//!   engine kills the agent outright (SIGKILL, or terminating its job)
//!   instead of winding it down: at once when its engine's connection
//!   drops, and once no engine has been connected for the shim's pre-warm
//!   window (an engine that died before it ever connected). A CLI that
//!   took no turn must exit without writing to its session. A shim that
//!   honours the mark says so in [`ShimInfo::prewarm`].
//! - [`STOPPING_FILE`]: the engine has told this shim to stop its agent (an
//!   empty file it writes just before [`ToShim::Stop`]). The agent may take
//!   seconds to go, and a new engine started meanwhile must not take it for
//!   one left running.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Bumped on any incompatible change to the messages or the journal format.
pub const PROTOCOL: u32 = 1;

pub const JOURNAL_FILE: &str = "journal";
pub const SHIM_FILE: &str = "shim.json";
pub const ENGINE_FILE: &str = "engine.json";
pub const LOG_FILE: &str = "shim.log";
pub const PREWARM_FILE: &str = "prewarm";
pub const STOPPING_FILE: &str = "stopping";

/// Which pipe a journal record or output frame belongs to. A terminal
/// agent's output (the PTY master) is [`Stream::Stdout`], its input
/// [`Stream::Stdin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    #[serde(rename = "o")]
    Stdout,
    #[serde(rename = "e")]
    Stderr,
    #[serde(rename = "i")]
    Stdin,
}

impl Stream {
    pub fn tag(self) -> u8 {
        match self {
            Stream::Stdout => b'o',
            Stream::Stderr => b'e',
            Stream::Stdin => b'i',
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            b'o' => Some(Stream::Stdout),
            b'e' => Some(Stream::Stderr),
            b'i' => Some(Stream::Stdin),
            _ => None,
        }
    }
}

/// Engine → shim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToShim {
    /// First message on every connection. `from` is a journal offset the shim
    /// previously reported (0 replays everything the journal still holds). A
    /// terminal agent's journal is trimmed as it grows (see
    /// [`journal::plan_trim`]): from an offset no longer there, the replay
    /// starts at the oldest record left, whose `at` is past `from`. A newer
    /// connection takes over from an older one; the older one is closed.
    Hello {
        proto: u32,
        from: u64,
        /// The shim's token from its info file, where the transport is not
        /// private to the user by itself (loopback TCP on Windows).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// Bytes for the agent's stdin (base64). Sent as whole lines by the
    /// engine, so a crash never leaves half a line in the journal.
    In { d: String },
    /// Close the agent's stdin: its own "wind down" signal.
    CloseStdin,
    /// Stop the agent and then the shim: close stdin, give the agent
    /// `grace_ms` to exit, SIGTERM its process group, then SIGKILL it. Once
    /// the agent is gone the shim reports [`FromShim::Exited`], removes its
    /// state and exits. Also how the engine releases a shim whose agent has
    /// already exited.
    Stop { grace_ms: u64 },
    /// A terminal agent (`--pty`) only: set the window size. The foreground
    /// job gets SIGWINCH even when the size is unchanged, so this also asks a
    /// TUI to redraw.
    Resize { cols: u16, rows: u16 },
    /// Send `signal` to the agent's process group, and to the terminal's
    /// foreground job when that is another group.
    Signal { signal: i32 },
}

/// Shim → engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FromShim {
    /// Answer to [`ToShim::Hello`]. `end` is the journal's end offset at the
    /// time: everything ever appended, whether or not it was trimmed since.
    Welcome {
        proto: u32,
        shim_pid: u32,
        child_pid: u32,
        end: u64,
        /// A terminal agent's current window size, `[cols, rows]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<[u16; 2]>,
        /// Something was written to the agent's stdin that the journal does
        /// not hold (its append failed), so the replay's stdin records are
        /// not everything the agent was sent. Absent from a shim that
        /// predates the field, which reads as false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stdin_unjournaled: bool,
        /// Something the agent wrote to stdout is missing from the journal
        /// (its append failed), so the replay's stdout records are not
        /// everything the agent said: an answer it gave may be absent.
        /// Absent from a shim that predates the field, which reads as false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stdout_unjournaled: bool,
        /// How many engines have connected so far, this one included: what an
        /// engine left for the next is out of date when another one drove the
        /// agent in between. Absent (0) from a shim that predates the field.
        #[serde(default)]
        engines: u64,
    },
    /// A journal record. During replay this includes stdin records; once
    /// live, only stdout and stderr. `at` is the record's journal offset.
    Out { s: Stream, at: u64, d: String },
    /// Replay is complete; everything after this is live. `at` is the
    /// journal offset the live stream continues from. The two flags are the
    /// welcome's, as they stand now: a journal write can fail while the
    /// replay is being sent, after the welcome went out. Absent (false) from
    /// a shim that predates them.
    Live {
        at: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stdin_unjournaled: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stdout_unjournaled: bool,
    },
    /// The agent exited and every byte it wrote has been sent.
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// The request could not be served; the shim closes the connection.
    Error { message: String },
}

/// Written by the shim to [`SHIM_FILE`] once it is serving.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimInfo {
    pub proto: u32,
    pub shim_pid: u32,
    pub child_pid: u32,
    /// Where to connect: a Unix socket path, or on Windows a loopback
    /// `host:port`.
    pub socket: PathBuf,
    pub started_at_ms: u64,
    /// What a hello must carry, when the transport needs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// This shim honours [`PREWARM_FILE`]. False from a shim that predates
    /// it: losing its engine would wind a pre-warmed agent down (and let it
    /// write to its session) instead of killing it, so an engine must not
    /// run a pre-warm under it. Not a protocol change: everything else such
    /// a shim does is the same.
    #[serde(default)]
    pub prewarm: bool,
}

pub fn encode_bytes(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn decode_bytes(data: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|error| error.to_string())
}

/// One message as a single line, newline included.
pub fn to_line<T: Serialize>(message: &T) -> Vec<u8> {
    let mut line = serde_json::to_vec(message).expect("protocol messages always serialize");
    line.push(b'\n');
    line
}

/// The journal: a sequence of records, each `tag (1 byte) | length (u32 LE)
/// | bytes`. A record's offset is the position of its tag byte, in the journal
/// as if nothing had been trimmed from its front ([`plan_trim`]).
pub mod journal {
    use super::Stream;
    use std::collections::VecDeque;
    use std::io::{self, Read};

    pub const HEADER: usize = 5;
    /// Upper bound on one record, so a corrupt length cannot make a reader
    /// allocate gigabytes. Writers chunk below it.
    pub const MAX_RECORD: usize = 1 << 24;

    pub fn header(stream: Stream, len: usize) -> [u8; HEADER] {
        assert!(len <= MAX_RECORD, "journal record too large");
        let len = (len as u32).to_le_bytes();
        [stream.tag(), len[0], len[1], len[2], len[3]]
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Record {
        pub offset: u64,
        pub stream: Stream,
        pub data: Vec<u8>,
    }

    /// Reads records from `offset` until `end` (exclusive). A record that
    /// starts before `end` but would run past it is an error: offsets handed
    /// out by the shim are always record boundaries.
    pub struct Reader<R> {
        inner: R,
        offset: u64,
        end: u64,
    }

    impl<R: Read> Reader<R> {
        /// `inner` must already be positioned at `offset`.
        pub fn new(inner: R, offset: u64, end: u64) -> Self {
            Self { inner, offset, end }
        }

        pub fn offset(&self) -> u64 {
            self.offset
        }

        pub fn into_inner(self) -> R {
            self.inner
        }

        pub fn next_record(&mut self) -> io::Result<Option<Record>> {
            if self.offset >= self.end {
                return Ok(None);
            }
            let mut head = [0u8; HEADER];
            self.inner.read_exact(&mut head)?;
            let stream = Stream::from_tag(head[0]).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "unknown journal record tag")
            })?;
            let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
            if len > MAX_RECORD || self.offset + (HEADER + len) as u64 > self.end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "journal record runs past the end",
                ));
            }
            let mut data = vec![0u8; len];
            self.inner.read_exact(&mut data)?;
            let record = Record {
                offset: self.offset,
                stream,
                data,
            };
            self.offset += (HEADER + len) as u64;
            Ok(Some(record))
        }
    }

    /// What to keep of a terminal agent's journal; see [`plan_trim`].
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Trim {
        /// Offset of the oldest record to keep.
        pub start: u64,
        /// A whole record to put in front of it: the last bracketed-paste
        /// switch the terminal made before `start`. Empty if it made none.
        pub lead: Vec<u8>,
    }

    /// Choose where to cut the front off a terminal agent's journal, read
    /// from its start by `reader`. What is kept is whole records holding at
    /// least `keep` bytes of output, except that `keep_most` bytes of
    /// journal are always enough (a journal can be mostly input).
    ///
    /// Only for terminals: an engine wants the end of their output and
    /// whether bracketed paste is on, which gates message delivery and may
    /// have been set once, at the start. Any other agent's journal is a
    /// protocol record, of which every line counts.
    pub fn plan_trim<R: Read>(
        reader: &mut Reader<R>,
        keep: u64,
        keep_most: u64,
    ) -> io::Result<Trim> {
        let mut start = reader.offset();
        // The records kept so far: where each ends, and its output bytes.
        let mut kept: VecDeque<(u64, u64)> = VecDeque::new();
        let mut output = 0;
        // Switches made in the records kept so far, by the offset of the
        // record each starts in, and the last one before them.
        let mut switches: VecDeque<(u64, u8)> = VecDeque::new();
        let mut before = None;
        let mut paste = PasteSwitch::default();
        while let Some(record) = reader.next_record()? {
            let mut bytes = 0;
            if record.stream == Stream::Stdout {
                bytes = record.data.len() as u64;
                paste.scan(record.offset, &record.data, &mut switches);
            }
            let end = reader.offset();
            kept.push_back((end, bytes));
            output += bytes;
            while let Some(&(next, first)) = kept.front() {
                if kept.len() == 1 || (output - first < keep && end - start <= keep_most) {
                    break;
                }
                kept.pop_front();
                output -= first;
                start = next;
            }
            while let Some(&(at, switch)) = switches.front() {
                if at >= start {
                    break;
                }
                switches.pop_front();
                before = Some(switch);
            }
        }
        let mut lead = Vec::new();
        if let Some(switch) = before {
            lead.extend_from_slice(&header(Stream::Stdout, PASTE_SWITCH.len() + 1));
            lead.extend_from_slice(PASTE_SWITCH);
            lead.push(switch);
        }
        Ok(Trim { start, lead })
    }

    /// Bracketed paste on ends in `h`, off in `l`.
    const PASTE_SWITCH: &[u8] = b"\x1b[?2004";

    /// Finds [`PASTE_SWITCH`]es in output that arrives in pieces.
    #[derive(Default)]
    struct PasteSwitch {
        /// How much of one the output so far ends in, and the offset of the
        /// record that part starts in.
        matched: usize,
        started: u64,
    }

    impl PasteSwitch {
        fn scan(&mut self, record: u64, data: &[u8], found: &mut VecDeque<(u64, u8)>) {
            let mut at = 0;
            // Colours fill output with escapes, but few question marks:
            // without one only the last two bytes can be part of a switch.
            // (A trim looks through megabytes while the terminal prints.)
            if self.matched == 0 && !data.contains(&PASTE_SWITCH[2]) {
                at = data.len().saturating_sub(2);
            }
            while at < data.len() {
                if self.matched == 0 {
                    match data[at..].iter().position(|&b| b == PASTE_SWITCH[0]) {
                        Some(skip) => at += skip,
                        None => return,
                    }
                }
                let byte = data[at];
                at += 1;
                if self.matched == PASTE_SWITCH.len() && matches!(byte, b'h' | b'l') {
                    found.push_back((self.started, byte));
                    self.matched = 0;
                } else if PASTE_SWITCH.get(self.matched) == Some(&byte) {
                    if self.matched == 0 {
                        self.started = record;
                    }
                    self.matched += 1;
                } else if byte == PASTE_SWITCH[0] {
                    // The only place an escape can start one over.
                    (self.matched, self.started) = (1, record);
                } else {
                    self.matched = 0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The journal-loss report is optional both ways: a shim that predates
    /// it reads as "nothing lost", and a shim that lost nothing says nothing
    /// an older engine could trip on.
    #[test]
    fn a_welcome_reports_lost_journal_writes_only_when_there_are_some() {
        let old: FromShim =
            serde_json::from_str(r#"{"t":"welcome","proto":1,"shim_pid":2,"child_pid":3,"end":0}"#)
                .unwrap();
        assert!(matches!(
            old,
            FromShim::Welcome {
                stdin_unjournaled: false,
                stdout_unjournaled: false,
                ..
            }
        ));
        let quiet = FromShim::Welcome {
            proto: 1,
            shim_pid: 2,
            child_pid: 3,
            end: 0,
            size: None,
            stdin_unjournaled: false,
            stdout_unjournaled: false,
            engines: 1,
        };
        let quiet_line = serde_json::to_string(&quiet).unwrap();
        assert!(!quiet_line.contains("stdin_unjournaled"));
        assert!(!quiet_line.contains("stdout_unjournaled"));
        let lost = FromShim::Welcome {
            proto: 1,
            shim_pid: 2,
            child_pid: 3,
            end: 0,
            size: None,
            stdin_unjournaled: true,
            stdout_unjournaled: false,
            engines: 1,
        };
        let line = serde_json::to_string(&lost).unwrap();
        assert!(line.contains(r#""stdin_unjournaled":true"#));
        assert!(!line.contains("stdout_unjournaled"));
        assert_eq!(serde_json::from_str::<FromShim>(&line).unwrap(), lost);
        let unheard = FromShim::Welcome {
            proto: 1,
            shim_pid: 2,
            child_pid: 3,
            end: 0,
            size: None,
            stdin_unjournaled: false,
            stdout_unjournaled: true,
            engines: 1,
        };
        let line = serde_json::to_string(&unheard).unwrap();
        assert!(line.contains(r#""stdout_unjournaled":true"#));
        assert_eq!(serde_json::from_str::<FromShim>(&line).unwrap(), unheard);
    }

    #[test]
    fn messages_round_trip_as_tagged_lines() {
        let line = to_line(&ToShim::Hello {
            proto: 1,
            from: 42,
            token: None,
        });
        assert_eq!(line, b"{\"t\":\"hello\",\"proto\":1,\"from\":42}\n");
        let out = FromShim::Out {
            s: Stream::Stdin,
            at: 7,
            d: encode_bytes(b"hi"),
        };
        let back: FromShim = serde_json::from_slice(&to_line(&out)).unwrap();
        assert_eq!(back, out);
        let stop: ToShim = serde_json::from_str("{\"t\":\"stop\",\"grace_ms\":3000}").unwrap();
        assert_eq!(stop, ToShim::Stop { grace_ms: 3000 });
    }

    #[test]
    fn journal_records_read_back_with_their_offsets() {
        let mut bytes = Vec::new();
        for (stream, data) in [(Stream::Stdout, &b"one\n"[..]), (Stream::Stdin, b"two")] {
            bytes.extend_from_slice(&journal::header(stream, data.len()));
            bytes.extend_from_slice(data);
        }
        let end = bytes.len() as u64;
        let mut reader = journal::Reader::new(&bytes[..], 0, end);
        let first = reader.next_record().unwrap().unwrap();
        assert_eq!((first.offset, first.stream), (0, Stream::Stdout));
        assert_eq!(first.data, b"one\n");
        let second = reader.next_record().unwrap().unwrap();
        assert_eq!((second.offset, second.stream), (9, Stream::Stdin));
        assert!(reader.next_record().unwrap().is_none());
        // A cut-off journal is an error, never a silently short record.
        let mut short = journal::Reader::new(&bytes[..], 0, end - 1);
        short.next_record().unwrap();
        assert!(short.next_record().is_err());
    }

    fn journal_of(records: &[(Stream, &[u8])]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (stream, data) in records {
            bytes.extend_from_slice(&journal::header(*stream, data.len()));
            bytes.extend_from_slice(data);
        }
        bytes
    }

    fn plan(records: &[(Stream, &[u8])], keep: u64, keep_most: u64) -> journal::Trim {
        let bytes = journal_of(records);
        let end = 1000 + bytes.len() as u64;
        let mut reader = journal::Reader::new(&bytes[..], 1000, end);
        journal::plan_trim(&mut reader, keep, keep_most).unwrap()
    }

    #[test]
    fn a_trim_keeps_whole_records_with_enough_output() {
        let out = Stream::Stdout;
        let records = [(out, &b"aaaaa"[..]), (out, b"bbbbb"), (out, b"ccccc")];
        // Ten bytes apart. Five bytes of output are the last record, six
        // need the one before it too.
        assert_eq!(plan(&records, 5, 1000).start, 1020);
        assert_eq!(plan(&records, 6, 1000).start, 1010);
        assert_eq!(plan(&records, 16, 1000).start, 1000);
        assert!(plan(&records, 5, 1000).lead.is_empty());
        // Input does not count as output, up to a point.
        let records = [(out, &b"aaaaa"[..]), (Stream::Stdin, &[b'x'; 95][..])];
        assert_eq!(plan(&records, 5, 1000).start, 1000);
        assert_eq!(plan(&records, 5, 100).start, 1010);
        // The last record stays, however large.
        assert_eq!(plan(&records, 5, 10).start, 1010);
    }

    #[test]
    fn a_trim_carries_the_last_paste_switch_it_drops() {
        let out = Stream::Stdout;
        let lead = |switch: &[u8]| journal_of(&[(out, switch)]);
        let on: &[u8] = b"$ \x1b[?2004h";
        let off: &[u8] = b"\x1b[?2004l\r\n";
        let end = (out, &b"tail"[..]);
        assert_eq!(plan(&[(out, on), end], 4, 99).lead, lead(b"\x1b[?2004h"));
        assert_eq!(
            plan(&[(out, on), (out, off), end], 4, 99).lead,
            lead(b"\x1b[?2004l")
        );
        // One cut across records, with input between them, some of it past
        // the cut: the part that is kept says nothing on its own.
        let cut = [
            (out, &b"\x1b\x1b[?2"[..]),
            (Stream::Stdin, b"\x1b[?2004l"),
            (out, b"0"),
            (out, b"04h"),
        ];
        assert_eq!(plan(&cut, 3, 99).lead, lead(b"\x1b[?2004h"));
        // Cut anywhere.
        for at in 0..=on.len() {
            let (head, tail) = on.split_at(at);
            assert_eq!(
                plan(&[(out, head), (out, tail), end], 4, 99).lead,
                lead(b"\x1b[?2004h")
            );
        }
        // Kept with its switch, or typed rather than printed: nothing.
        assert!(plan(&[end, (out, on)], 4, 99).lead.is_empty());
        assert!(plan(&[(Stream::Stdin, on), end], 4, 9).lead.is_empty());
        assert!(plan(&[(out, b"\x1b[?2004"), (out, b"xh"), end], 4, 99)
            .lead
            .is_empty());
    }
}
