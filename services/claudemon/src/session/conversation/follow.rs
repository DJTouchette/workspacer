//! Reading a provider's file into the chat of a session that runs: for a driver
//! whose agent says some of it, or all, only there. (Of a Claude terminal
//! session [`super::tail`] does it, of one that nobody runs an import.)

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dashmap::DashMap;

use super::file::{for_each_line, FileReader, Gain, Joining, Place};
use super::import::{History, WRITE_WAIT};
use super::tail::MAX_TAIL_READ_BYTES;
use super::turns::Settled;
use super::ConversationStore;

#[cfg(test)]
mod tests;

/// A file and how far it was read.
pub struct Following {
    path: PathBuf,
    offset: u64,
    joining: Joining,
    /// The chat had this much of it when this began, if it was settled.
    had: Option<u64>,
    /// The chat began with this file.
    fresh: bool,
    /// There is more to read.
    pub behind: bool,
    /// How long the file was at the last read.
    pub seen: u64,
}

/// A file that is read into a chat as it grows, and how long it was when it
/// was last read to its end.
type Along = Arc<Mutex<(PathBuf, u64)>>;
pub(super) type AllAlong = Arc<DashMap<String, Along>>;

/// Says so while there is one that reads the chat of a session from its file a
/// moment after that is written ([`ConversationStore::until_read`]).
pub struct ReadsAlong {
    session_id: String,
    this: Along,
    all: AllAlong,
}

impl ReadsAlong {
    /// The chat has all of the file, which is `seen` bytes long.
    pub fn has_read(&self, path: &Path, seen: u64) {
        let mut this = self.this.lock().unwrap_or_else(PoisonError::into_inner);
        *this = (path.to_owned(), seen);
    }
}

impl ReadsAlong {
    pub(super) fn is_of(&self, path: &Path) -> bool {
        self.this.lock().unwrap_or_else(PoisonError::into_inner).0 == path
    }
}

impl Drop for ReadsAlong {
    fn drop(&mut self) {
        let is_it = |_: &String, one: &Along| Arc::ptr_eq(one, &self.this);
        self.all.remove_if(&self.session_id, is_it);
    }
}

/// What one read brought the chat.
pub struct News {
    gains: Vec<Gain>,
    place: Place,
}

impl Following {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read on for at most [`MAX_TAIL_READ_BYTES`] and the line there
    /// (blocking). `each` gets every line, and whether the chat had it when
    /// this began. What it brought is to be added
    /// ([`ConversationStore::take_news`]) before the next.
    pub fn read(&mut self, mut each: impl FnMut(&[u8], bool)) -> std::io::Result<News> {
        let len = std::fs::metadata(&self.path)?.len();
        let until = self.offset + MAX_TAIL_READ_BYTES;
        let mut gains = Vec::new();
        let joining = &mut self.joining;
        let had = self.had;
        self.offset = for_each_line(&self.path, self.offset, len, |line, end| {
            let held = had.map_or_else(|| joining.held_line(end), |had| end <= had);
            let gain = joining.read(line, end);
            if !gain.is_nothing() {
                gains.push(gain);
            }
            each(line, held);
            end < until
        })?;
        self.behind = self.offset < len && self.offset >= until;
        self.seen = len;
        let place = joining.place(&self.path, if self.behind { 0 } else { len })?;
        Ok(News { gains, place })
    }
}

impl ConversationStore {
    /// Begin to read the file at `path` into the chat of `session_id`, from its
    /// first line (blocking).
    pub fn follow(
        &self,
        session_id: &str,
        path: &Path,
        reader: impl Fn() -> Box<dyn FileReader>,
    ) -> std::io::Result<Following> {
        let fresh = self.seq(session_id) == 0;
        let settled = self.catch_up(session_id, path, &*reader())?;
        if let Some(problem) = settled
            .as_ref()
            .and_then(|settled| settled.problem.as_ref())
        {
            tracing::warn!(session = %session_id, %problem, "a chat lacks some of what was said before");
        }
        let place = self.saved_place(session_id).unwrap_or_default();
        Ok(Following {
            path: path.to_owned(),
            offset: 0,
            joining: Joining::begin(path, reader(), &place, self.held(session_id))?,
            had: settled.map(|settled| settled.had),
            fresh,
            behind: true,
            seen: 0,
        })
    }

    /// The caller begins to read the file at `path` into the chat of
    /// `session_id` as it grows, for as long as it has what this returns. To be
    /// asked for before the chat is opened.
    pub fn reads_along(&self, session_id: &str, path: &Path) -> ReadsAlong {
        let this = Arc::new(Mutex::new((path.to_owned(), 0)));
        self.reading.insert(session_id.to_owned(), this.clone());
        ReadsAlong {
            session_id: session_id.to_owned(),
            this,
            all: self.reading.clone(),
        }
    }

    /// Wait until the chat of `session_id` has what is in its file now, if it
    /// is read from there while the session runs, but no longer than `limit`.
    pub async fn until_read(&self, session_id: &str, limit: Duration) {
        let read = || {
            let along = self.reading.get(session_id)?;
            let (path, seen) = &*along.lock().unwrap_or_else(PoisonError::into_inner);
            Some((path.clone(), *seen))
        };
        let until = Instant::now() + limit;
        let mut now: Option<(PathBuf, u64)> = None;
        while let Some((file, seen)) = read().filter(|_| self.is_driven(session_id)) {
            let len = match now.take_if(|(path, _)| *path == file) {
                Some((_, len)) => len,
                None => match tokio::fs::metadata(&file).await {
                    Ok(file) => file.len(),
                    Err(_) => return,
                },
            };
            if seen >= len {
                return;
            }
            now = Some((file, len));
            if Instant::now() >= until {
                tracing::warn!(session = %session_id, "a chat is shown without the end of its transcript, which is not read yet");
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Add what the chat of `session_id` lacks of its file.
    pub fn take_news(&self, session_id: &str, following: &Following, news: News) {
        let history = self.known_history(session_id);
        let place = Some((news.place, false));
        self.take_in(session_id, news.gains, place, &history, following.fresh);
    }

    fn known_history(&self, session_id: &str) -> History {
        History {
            preambles: self.launch_preambles(session_id).unwrap_or_default(),
            decisions: self.known_decisions(session_id),
            ..History::default()
        }
    }

    /// Bring the chat of a session its driver runs in order with the file at
    /// `path` (blocking): its agent said something while nobody listened.
    /// `None` for a file that is only followed.
    pub fn catch_up(
        &self,
        session_id: &str,
        path: &Path,
        reader: &dyn FileReader,
    ) -> std::io::Result<Option<Settled>> {
        if self.saver().is_none() {
            // Nobody opened it then.
            let log = self.logs.entry(session_id.to_owned());
            log.or_insert_with(|| self.log_to_append_to(session_id));
        }
        let history = self.known_history(session_id);
        self.settle(session_id, path, reader, &history, || {
            if self.has_room(session_id) {
                return Ok(());
            }
            self.flush_chats(WRITE_WAIT);
            match self.has_room(session_id) {
                true => Ok(()),
                false => Err(std::io::Error::other(self.not_written())),
            }
        })
    }
}
