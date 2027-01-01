//! Reading a provider's file into the chat of a session that runs: for a driver
//! whose agent says some of it, or all, only there. (Of a Claude terminal
//! session [`super::tail`] does it, of one that nobody runs an import.)

use std::path::{Path, PathBuf};

use super::file::{for_each_line, FileReader, Gain, Joining, Place};
use super::import::{History, PART_ITEMS, WRITE_WAIT};
use super::tail::MAX_TAIL_READ_BYTES;
use super::ConversationStore;

#[cfg(test)]
mod tests;

/// A file and how far it was read.
pub struct Following {
    path: PathBuf,
    offset: u64,
    joining: Joining,
    /// The chat began with this file.
    fresh: bool,
    /// There is more to read.
    pub behind: bool,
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
        let mut items = 0;
        while joining.has_more() && items < PART_ITEMS {
            let gain = joining.more();
            items += gain.items.len();
            gains.push(gain);
        }
        if !joining.has_more() {
            self.offset = for_each_line(&self.path, self.offset, len, |line, end| {
                let held = joining.held_line(end);
                let gain = joining.read(line, end);
                if !gain.is_nothing() {
                    gains.push(gain);
                }
                each(line, held);
                end < until && !joining.has_more()
            })?;
        }
        self.behind = joining.has_more() || self.offset < len && self.offset >= until;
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
        reader: Box<dyn FileReader>,
    ) -> std::io::Result<Following> {
        let place = self.saved_place(session_id).unwrap_or_default();
        Ok(Following {
            path: path.to_owned(),
            offset: 0,
            joining: Joining::begin(path, reader, &place, self.held(session_id))?,
            fresh: self.seq(session_id) == 0,
            behind: true,
        })
    }

    /// Add what the chat of `session_id` lacks of its file.
    pub fn take_news(&self, session_id: &str, following: &Following, news: News) {
        let history = History {
            preambles: self.launch_preambles(session_id).unwrap_or_default(),
            decisions: self.known_decisions(session_id),
            ..History::default()
        };
        let place = Some((news.place, false));
        self.take_in(session_id, news.gains, place, &history, following.fresh);
    }

    /// Bring the chat of a session its driver runs up to the file at `path`
    /// (blocking): its agent said something while nobody listened.
    pub fn catch_up(
        &self,
        session_id: &str,
        path: &Path,
        reader: Box<dyn FileReader>,
    ) -> std::io::Result<()> {
        let mut following = self.follow(session_id, path, reader)?;
        while following.behind {
            if !self.has_room(session_id) {
                self.flush_chats(WRITE_WAIT);
                if !self.has_room(session_id) {
                    return Err(std::io::Error::other(self.not_written()));
                }
            }
            let news = following.read(|_, _| ())?;
            self.take_news(session_id, &following, news);
        }
        Ok(())
    }
}
