//! Splits: chats kept side by side, several of them for each hub, in a file
//! of this device beside its settings. Which chats and in what order, how
//! wide each is and which one was in use; drawing them is the window's
//! (`ui::conversation::split`).
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Chats in one split at most.
pub const MOST: usize = 3;
/// A chat is never drawn narrower than this beside another (unzoomed).
pub const MIN_WIDTH: f32 = 400.;
/// Nor shorter than this above another, in a tall window.
pub const MIN_HEIGHT: f32 = 280.;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Split {
    pub id: u64,
    /// What the user called it; else it goes by its chats' names.
    pub name: Option<String>,
    /// Session ids, left to right (or top to bottom).
    pub chats: Vec<String>,
    /// Each chat's part of the room; together 1.
    pub shares: Vec<f32>,
    /// The chat in use, by its place.
    pub active: usize,
}

/// A hub's splits, in the order the sidebar lists them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Splits {
    pub all: Vec<Split>,
    /// The one on screen; `None` while a chat is open by itself.
    pub open: Option<u64>,
    /// The chat last open by itself, which the next start opens again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alone: Option<String>,
    /// The highest number of a split that was separated or had a chat taken
    /// out, and may come back.
    #[serde(skip)]
    last_taken: u64,
}

/// How a split's chats share the room there is.
#[derive(Clone, Debug, PartialEq)]
pub enum Fit {
    /// Left to right, each this wide.
    Beside(Vec<f32>),
    /// Top to bottom, each this tall.
    Stacked(Vec<f32>),
    /// No room for all: the one in use alone.
    One,
}

/// What came of asking for a chat beside the one shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    /// It is on screen, added or there already.
    Shown,
    /// The split has as many chats as it holds.
    Full,
    /// The chat shown by itself is the one asked for.
    Same,
}

/// A chat that was archived out of a split, to be put back if that is undone.
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    pub session: String,
    /// The split as it was, and its place in the list.
    pub was: Split,
    /// The order of its chats, those that had gone before this one too.
    order: Vec<String>,
    at: usize,
    /// It was on screen.
    open: bool,
}

/// A split whose chats were separated, to be put back if that is undone.
#[derive(Clone, Debug, PartialEq)]
pub struct Separated {
    pub split: Split,
    /// Its place in the list.
    at: usize,
    /// It was on screen.
    open: bool,
}

/// Where this device keeps them. Not in the settings: which chat is in use
/// changes with every click, and an older version drops what it does not
/// know from that file.
pub fn path(settings: &Path) -> PathBuf {
    settings.with_file_name("native-splits.json")
}

/// Each hub's by itself: one that cannot be read takes no other with it.
fn read(path: &Path) -> BTreeMap<String, serde_json::Value> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn load(path: &Path, hub: &str) -> Splits {
    let kept = read(path).remove(hub);
    let mut splits: Splits = kept
        .and_then(|kept| serde_json::from_value(kept).ok())
        .unwrap_or_default();
    splits.tidy();
    splits
}

/// Write `hub`'s splits; the other hubs' stay as the file has them.
pub fn save(path: &Path, hub: &str, splits: &Splits) -> anyhow::Result<()> {
    let mut all = read(path);
    if splits.is_empty() && splits.alone.is_none() {
        if all.remove(hub).is_none() {
            return Ok(());
        }
    } else {
        all.insert(hub.to_owned(), serde_json::to_value(splits)?);
    }
    crate::sessions::kept_drafts::write_private(path, &serde_json::to_vec_pretty(&all)?)
}

/// Write only which chat was open by itself. Another copy of the app may have
/// written `hub`'s splits since they were read here: those stay.
pub fn save_alone(path: &Path, hub: &str, alone: Option<String>) -> anyhow::Result<()> {
    let mut splits = load(path, hub);
    splits.alone = alone;
    save(path, hub, &splits)
}

impl Split {
    fn new(id: u64, chats: Vec<String>) -> Self {
        let mut split = Self {
            id,
            chats,
            ..Default::default()
        };
        split.even();
        split
    }

    pub fn active(&self) -> Option<&str> {
        self.chats.get(self.active).map(String::as_str)
    }

    pub fn place(&self, session: &str) -> Option<usize> {
        self.chats.iter().position(|chat| chat == session)
    }

    /// `now` takes the place of `was`. `false` when it has one already.
    pub fn replace(&mut self, was: &str, now: &str) -> bool {
        if self.place(now).is_some() {
            return false;
        }
        if let Some(ix) = self.place(was) {
            self.chats[ix] = now.to_owned();
        }
        true
    }

    /// Every chat gets as much as the others.
    pub fn even(&mut self) {
        let count = self.chats.len().max(1);
        self.shares = vec![1. / count as f32; self.chats.len()];
    }

    /// The edge after chat `ix` moves by `delta`, a part of the whole room;
    /// neither neighbour gets less than `least`.
    pub fn drag(&mut self, ix: usize, delta: f32, least: f32) {
        if ix + 1 >= self.shares.len() || !delta.is_finite() {
            return;
        }
        let both = self.shares[ix] + self.shares[ix + 1];
        if both < least * 2. {
            return;
        }
        let first = (self.shares[ix] + delta).clamp(least, both - least);
        self.shares[ix] = first;
        self.shares[ix + 1] = both - first;
    }

    /// `room` handed out by share, none below `least`; `None` when that
    /// cannot be.
    fn hand_out(&self, room: f32, least: f32) -> Option<Vec<f32>> {
        let count = self.chats.len();
        if count == 0 || room < least * count as f32 {
            return None;
        }
        // Those whose share is too little get the least, and the others
        // split what is left; at most once per chat.
        let mut short = vec![false; count];
        loop {
            let held = short.iter().filter(|s| **s).count();
            let left = room - least * held as f32;
            let shares: f32 = (0..count)
                .filter(|ix| !short[*ix])
                .map(|ix| self.shares[ix])
                .sum();
            let sizes: Vec<f32> = (0..count)
                .map(|ix| match short[ix] {
                    true => least,
                    false => left * self.shares[ix] / shares,
                })
                .collect();
            let Some(ix) = (0..count).find(|ix| !short[*ix] && sizes[*ix] < least - 0.01) else {
                return Some(sizes);
            };
            short[ix] = true;
        }
    }

    pub fn fit(&self, width: f32, height: f32, tall: bool) -> Fit {
        let beside = || self.hand_out(width, MIN_WIDTH).map(Fit::Beside);
        let stacked = || self.hand_out(height, MIN_HEIGHT).map(Fit::Stacked);
        let fit = if tall {
            stacked().or_else(beside)
        } else {
            beside()
        };
        fit.unwrap_or(Fit::One)
    }

    /// Whether what was read can be used, its shares put right.
    fn tidy(&mut self) -> bool {
        let mut seen = std::collections::BTreeSet::new();
        self.chats
            .retain(|chat| !chat.is_empty() && seen.insert(chat.clone()));
        self.chats.truncate(MOST);
        let whole: f32 = self.shares.iter().sum();
        if self.shares.len() != self.chats.len()
            || self.shares.iter().any(|s| !s.is_finite() || *s <= 0.)
            || (whole - 1.).abs() > 0.01
        {
            self.even();
        }
        self.active = self.active.min(self.chats.len().saturating_sub(1));
        self.chats.len() > 1
    }

    /// Without `session`, which is deleted.
    pub fn forget(&mut self, session: &str) {
        if let Some(ix) = self.place(session) {
            self.remove(ix);
        }
    }

    fn remove(&mut self, ix: usize) {
        self.chats.remove(ix);
        let gone = self.shares.remove(ix);
        // The neighbour it was beside grows over its place.
        if let Some(beside) = self.shares.get_mut(ix.saturating_sub(1)) {
            *beside += gone;
        }
        if self.active > ix || self.active >= self.chats.len() {
            self.active = self.active.saturating_sub(1);
        }
    }
}

impl Splits {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    pub fn get(&self, id: u64) -> Option<&Split> {
        self.all.iter().find(|split| split.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Split> {
        self.all.iter_mut().find(|split| split.id == id)
    }

    /// The split on screen.
    pub fn shown(&self) -> Option<&Split> {
        self.get(self.open?)
    }

    pub fn shown_mut(&mut self) -> Option<&mut Split> {
        self.get_mut(self.open?)
    }

    /// Settings are a file anyone can edit: whatever cannot be drawn goes.
    pub fn tidy(&mut self) {
        let mut ids = std::collections::BTreeSet::new();
        self.all
            .retain_mut(|split| ids.insert(split.id) && split.tidy());
        if self.shown().is_none() {
            self.open = None;
        }
    }

    /// Put `session` beside `shown`, the chat in use: into the split on
    /// screen, else into a new one, and in use from now on. A split of just
    /// these two that is there already is opened again.
    pub fn beside(&mut self, shown: &str, session: &str) -> Beside {
        if let Some(split) = self.shown_mut() {
            if let Some(ix) = split.place(session) {
                split.active = ix;
                return Beside::Shown;
            }
            if split.chats.len() >= MOST {
                return Beside::Full;
            }
            let ix = split.active + 1;
            split.chats.insert(ix, session.to_owned());
            split.active = ix;
            split.even();
            return Beside::Shown;
        }
        if shown == session {
            return Beside::Same;
        }
        let same = self.all.iter_mut().find(|split| {
            split.chats.len() == 2 && split.place(shown).is_some() && split.place(session).is_some()
        });
        let id = match same {
            Some(split) => {
                split.active = split.place(session).unwrap_or_default();
                split.id
            }
            None => {
                let id = self.next_id();
                let mut split = Split::new(id, vec![shown.to_owned(), session.to_owned()]);
                split.active = 1;
                self.all.push(split);
                id
            }
        };
        self.open = Some(id);
        Beside::Shown
    }

    /// Take the chat out of split `id`. One chat is no split: it goes with
    /// the last but one, and the chat left is returned when it was on screen.
    pub fn take_out(&mut self, id: u64, session: &str) -> Option<String> {
        let at = self.all.iter().position(|split| split.id == id)?;
        let split = &mut self.all[at];
        split.remove(split.place(session)?);
        if split.chats.len() > 1 {
            return None;
        }
        let split = self.all.remove(at);
        if self.open != Some(id) {
            return None;
        }
        self.open = None;
        split.chats.into_iter().next()
    }

    /// Take `session` out of every split it is in. `before`: the chats that
    /// were taken out already, and may go back.
    pub fn take_away(&mut self, session: &str, before: &[Taken]) -> Vec<Taken> {
        let mut taken = Vec::new();
        for (at, was) in self.all.clone().into_iter().enumerate() {
            if was.place(session).is_some() {
                let open = self.open == Some(was.id);
                self.last_taken = self.last_taken.max(was.id);
                self.take_out(was.id, session);
                let mut same = before.iter().rev().filter(|taken| taken.was.id == was.id);
                let order = same.next().map(|taken| &taken.order);
                let order = order.filter(|order| was.chats.iter().all(|id| order.contains(id)));
                taken.push(Taken {
                    session: session.to_owned(),
                    order: order.unwrap_or(&was.chats).clone(),
                    was,
                    at,
                    open,
                });
            }
        }
        taken
    }

    /// Whether [`Self::put_back`] has a place for it now: its split is still
    /// there, or another chat of it is, which `away` ones are not.
    pub fn can_return(&self, taken: &Taken, away: impl Fn(&str) -> bool) -> bool {
        let mut others = taken.was.chats.iter().filter(|id| **id != taken.session);
        self.get(taken.was.id).is_some() || others.any(|id| !away(id))
    }

    /// Undo [`Self::take_away`], as far as what was done since allows; chats
    /// that are `away` do not come back with it. `true` when the split is to
    /// be opened again: it ended with the chat, and `shown` is what was left
    /// of it.
    pub fn put_back(
        &mut self,
        taken: Taken,
        shown: Option<&str>,
        away: impl Fn(&str) -> bool,
    ) -> bool {
        let Taken {
            session,
            was,
            order,
            at,
            open,
        } = taken;
        if let Some(split) = self.get_mut(was.id) {
            if split.place(&session).is_none() && split.chats.len() < MOST {
                // After the one it was after.
                let ix = order.iter().position(|id| *id == session);
                let before = order[..ix.unwrap_or_default()].iter().rev();
                let ix = { before }
                    .find_map(|id| split.place(id))
                    .map_or(0, |ix| ix + 1);
                split.chats.insert(ix, session);
                if split.active >= ix {
                    split.active += 1;
                }
                split.even();
                if split.chats == was.chats {
                    split.shares = was.shares;
                }
            }
            return false;
        }
        let open = open && shown != Some(&session);
        let was = Separated {
            split: was,
            at,
            open,
        };
        self.rejoin(was, shown, |id| *id != session && away(id))
    }

    /// Undo [`Self::separate`], without the chats that are `away`. `true`
    /// when the split is open again, as it was: `shown` is one of its chats.
    pub fn rejoin(
        &mut self,
        separated: Separated,
        shown: Option<&str>,
        away: impl Fn(&str) -> bool,
    ) -> bool {
        let Separated {
            mut split,
            at,
            open,
        } = separated;
        while let Some(ix) = split.chats.iter().position(|id| away(id)) {
            split.remove(ix);
        }
        let again = |other: &Split| {
            other.chats.len() == split.chats.len()
                && split.chats.iter().all(|chat| other.place(chat).is_some())
        };
        if split.chats.len() < 2 || self.all.iter().any(again) {
            return false;
        }
        // Go on in the chat that is on screen.
        let on_screen = shown.and_then(|shown| split.place(shown));
        if let Some(ix) = on_screen {
            split.active = ix;
        }
        let reopen = open && self.open.is_none() && on_screen.is_some();
        if reopen {
            self.open = Some(split.id);
        }
        self.all.insert(at.min(self.all.len()), split);
        reopen
    }

    /// A number no split has, nor one that a chat can still go back to.
    fn next_id(&self) -> u64 {
        let ids = self.all.iter().map(|split| split.id);
        ids.max().unwrap_or(0).max(self.last_taken) + 1
    }

    /// Undo a split: its chats stay, each by itself.
    pub fn separate(&mut self, id: u64) -> Option<Separated> {
        let at = self.all.iter().position(|split| split.id == id)?;
        let open = self.open == Some(id);
        if open {
            self.open = None;
        }
        self.last_taken = self.last_taken.max(id);
        let split = self.all.remove(at);
        Some(Separated { split, at, open })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> Splits {
        let mut splits = Splits::default();
        assert_eq!(splits.beside("a", "b"), Beside::Shown);
        splits
    }

    #[test]
    fn several_splits_are_kept_and_the_same_pair_only_once() {
        let mut splits = pair();
        assert_eq!(splits.shown().unwrap().chats, ["a", "b"]);
        assert_eq!(splits.shown().unwrap().active(), Some("b"));
        splits.open = None;
        assert_eq!(splits.beside("a", "a"), Beside::Same);
        splits.beside("a", "c");
        assert_eq!(splits.all.len(), 2);
        splits.open = None;
        // Asked the other way round, it is the first one again.
        splits.beside("b", "a");
        assert_eq!(splits.all.len(), 2);
        assert_eq!(splits.open, Some(1));
        assert_eq!(splits.shown().unwrap().active(), Some("a"));
    }

    #[test]
    fn a_chat_joins_after_the_one_in_use_until_the_split_is_full() {
        let mut splits = pair();
        splits.shown_mut().unwrap().active = 0;
        assert_eq!(splits.beside("a", "c"), Beside::Shown);
        assert_eq!(splits.shown().unwrap().chats, ["a", "c", "b"]);
        assert_eq!(splits.beside("c", "d"), Beside::Full);
        // One that is there is only put in use.
        assert_eq!(splits.beside("c", "b"), Beside::Shown);
        assert_eq!(splits.shown().unwrap().active, 2);
    }

    #[test]
    fn a_split_ends_with_its_last_but_one_chat() {
        let mut splits = pair();
        splits.beside("b", "c");
        assert_eq!(splits.take_out(1, "a"), None);
        assert_eq!(splits.shown().unwrap().active(), Some("c"));
        assert_eq!(splits.shown().unwrap().shares.iter().sum::<f32>(), 1.);
        assert_eq!(splits.take_out(1, "c").as_deref(), Some("b"));
        assert!(splits.is_empty() && splits.open.is_none());
        // One that is not on screen ends without changing what is.
        let mut splits = pair();
        splits.open = None;
        assert_eq!(splits.take_out(1, "a"), None);
        assert!(splits.is_empty());
    }

    /// Nothing else is archived.
    fn none(_: &str) -> bool {
        false
    }

    #[test]
    fn a_separated_split_comes_back_as_it_was() {
        let mut splits = pair();
        splits.shown_mut().unwrap().name = Some("Login".into());
        splits.shown_mut().unwrap().shares = vec![0.3, 0.7];
        let before = splits.clone();
        let separated = splits.separate(1).unwrap();
        assert!(splits.is_empty() && splits.open.is_none());
        assert!(splits.rejoin(separated.clone(), Some("b"), none));
        assert_eq!((&splits.all, splits.open), (&before.all, before.open));
        // It does not push aside what was opened since, nor take its number.
        let mut splits = pair();
        splits.separate(1);
        splits.beside("c", "d");
        assert!(!splits.rejoin(separated.clone(), Some("c"), none));
        assert_eq!(splits.open, Some(2));
        assert_eq!(splits.all.len(), 2);
        // Nor does it come back with one chat, or twice.
        let mut splits = Splits::default();
        assert!(!splits.rejoin(separated.clone(), Some("b"), |id| id == "a"));
        assert!(splits.is_empty());
        let mut splits = pair();
        assert!(!splits.rejoin(separated, Some("b"), none));
        assert_eq!(splits.all.len(), 1);
    }

    #[test]
    fn an_archived_chat_comes_back_to_its_place() {
        let mut splits = pair();
        splits.beside("b", "c");
        splits.shown_mut().unwrap().shares = vec![0.2, 0.3, 0.5];
        splits.shown_mut().unwrap().active = 2;
        let before = splits.clone();
        let taken = splits.take_away("a", &[]);
        assert_eq!(splits.shown().unwrap().chats, ["b", "c"]);
        assert_eq!(splits.shown().unwrap().active(), Some("c"));
        for taken in taken {
            assert!(!splits.put_back(taken, Some("c"), none));
        }
        assert_eq!((&splits.all, splits.open), (&before.all, before.open));
        // A split of two ends, and opens again on the chat that was left.
        let mut splits = pair();
        let mut taken = splits.take_away("b", &[]);
        assert!(splits.is_empty() && splits.open.is_none());
        assert!(splits.put_back(taken.remove(0), Some("a"), none));
        assert_eq!(splits.shown().unwrap().chats, ["a", "b"]);
        assert_eq!(splits.shown().unwrap().active(), Some("a"));
    }

    #[test]
    fn a_chat_that_comes_back_changes_nothing_else() {
        // The window went elsewhere: the split is only in the list.
        let mut splits = pair();
        let mut taken = splits.take_away("b", &[]);
        assert!(!splits.put_back(taken.remove(0), Some("z"), none));
        assert_eq!((splits.all.len(), splits.open), (1, None));
        // Another split has the number by now.
        let mut splits = pair();
        let mut taken = splits.take_away("b", &[]);
        splits.beside("x", "y");
        assert!(!splits.put_back(taken.remove(0), Some("y"), none));
        assert_eq!(splits.shown().unwrap().chats, ["x", "y"]);
        assert_eq!(splits.all[0].chats, ["a", "b"]);
        assert_ne!(splits.all[0].id, splits.all[1].id);
        // One made since with the chat that was left is not its split.
        let mut splits = pair();
        let mut taken = splits.take_away("b", &[]);
        splits.beside("a", "c");
        assert!(!splits.put_back(taken.remove(0), Some("c"), none));
        assert_eq!(splits.shown().unwrap().chats, ["a", "c"]);
        assert_eq!(splits.all[0].chats, ["a", "b"]);
        // The same two were put side by side again meanwhile.
        let mut splits = pair();
        let mut taken = splits.take_away("b", &[]);
        splits.beside("a", "b");
        assert!(!splits.put_back(taken.remove(0), Some("b"), none));
        assert_eq!(splits.all.len(), 1);
    }

    /// Undone in the order they went, not the last one first.
    #[test]
    fn a_chat_does_not_bring_back_one_that_is_away() {
        let mut splits = pair();
        splits.beside("b", "c");
        let mut a = splits.take_away("a", &[]);
        let mut c = splits.take_away("c", &[]);
        assert!(splits.put_back(a.remove(0), Some("b"), |id| id == "c"));
        assert_eq!(splits.shown().unwrap().chats, ["a", "b"]);
        assert!(!splits.put_back(c.remove(0), Some("b"), none));
        assert_eq!(splits.shown().unwrap().chats, ["a", "b", "c"]);
        // Whichever goes first, each has its own place.
        for (first, second) in [("a", "b"), ("b", "c"), ("c", "b"), ("b", "a")] {
            let mut splits = pair();
            splits.beside("b", "c");
            let one = splits.take_away(first, &[]);
            let two = splits.take_away(second, &one);
            for taken in one.into_iter().chain(two) {
                splits.put_back(taken, None, |id| id == second);
            }
            assert_eq!(splits.all[0].chats, ["a", "b", "c"], "{first} {second}");
        }
        // Alone, it waits for another.
        let mut splits = pair();
        let a = splits.take_away("a", &[]).remove(0);
        assert!(!splits.can_return(&a, |id| id == "b"));
        assert!(splits.can_return(&a, none));
    }

    #[test]
    fn room_is_shared_and_no_chat_is_too_narrow() {
        let mut split = Split::new(1, vec!["a".into(), "b".into()]);
        assert_eq!(split.fit(1000., 700., false), Fit::Beside(vec![500.; 2]));
        assert_eq!(split.fit(799., 700., false), Fit::One);
        split.shares = vec![0.9, 0.1];
        assert_eq!(split.fit(1000., 700., false), Fit::Beside(vec![600., 400.]));
        // A tall window puts them one above the other, if they fit so.
        split.even();
        assert_eq!(split.fit(600., 1000., true), Fit::Stacked(vec![500.; 2]));
        assert_eq!(split.fit(900., 500., true), Fit::Beside(vec![450.; 2]));
        assert_eq!(split.fit(600., 500., true), Fit::One);
    }

    #[test]
    fn a_divider_moves_between_its_neighbours() {
        let mut split = Split::new(1, vec!["a".into(), "b".into(), "c".into()]);
        let last = split.shares[2];
        split.drag(0, 0.05, 0.25);
        assert!((split.shares[0] - (1. / 3. + 0.05)).abs() < 0.001);
        assert_eq!(split.shares[2], last);
        split.drag(0, 5., 0.25);
        assert_eq!(split.shares[1], 0.25);
        split.drag(2, 0.1, 0.25);
        split.drag(0, f32::NAN, 0.25);
        assert!((split.shares.iter().sum::<f32>() - 1.).abs() < 0.001);
    }

    #[test]
    fn each_hub_keeps_its_own() {
        let dir = std::env::temp_dir().join(format!("wks-splits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = path(&dir.join("native-settings.json"));
        assert!(load(&path, "one").is_empty());
        save(&path, "one", &pair()).unwrap();
        save(&path, "two", &Splits::default()).unwrap();
        assert_eq!(load(&path, "one"), pair());
        assert!(load(&path, "two").is_empty());
        save(&path, "one", &Splits::default()).unwrap();
        assert!(load(&path, "one").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_edited_by_hand_is_put_right() {
        let mut splits: Splits = serde_json::from_value(serde_json::json!({
            "all": [
                {"id": 1, "chats": ["a", "a"]},
                {"id": 2, "chats": ["a", "b"], "shares": [-1.0, 2.0], "active": 9},
                {"id": 2, "chats": ["c", "d"]},
                {"id": 3, "chats": ["a", "b", "c", "d"], "shares": [0.2, 0.3, 0.5]},
            ],
            "open": 1,
        }))
        .unwrap();
        splits.tidy();
        assert_eq!(splits.all.iter().map(|s| s.id).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(splits.open, None);
        assert_eq!(
            (splits.all[0].active, &splits.all[0].shares[..]),
            (1, &[0.5; 2][..])
        );
        assert_eq!(splits.all[1].shares, [0.2, 0.3, 0.5]);
    }

    #[test]
    fn a_hub_that_cannot_be_read_takes_no_other_with_it() {
        let dir = std::env::temp_dir().join(format!("wks-splits-hubs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("splits.json");
        std::fs::write(&path, r#"{"old": 7, "one": {"all": 3}}"#).unwrap();
        assert_eq!(load(&path, "one"), Splits::default());
        save(&path, "one", &pair()).unwrap();
        assert_eq!(load(&path, "one"), pair());
        assert_eq!(read(&path)["old"], 7);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
