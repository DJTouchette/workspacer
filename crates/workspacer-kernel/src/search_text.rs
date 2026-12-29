//! What a person typed into a search, and where it is in a text: one rule for
//! the engine (what was said), the hub (attached references) and the clients
//! (which mark the words they show).
//!
//! Every word must be in the text, in any order and in any case, each as part
//! of a word or whole. Words in quotes stand together as written. A word that
//! starts or ends with a digit matches whole numbers only on that side, so
//! `proj-7` never finds `proj-71` and `42` never finds `1423`, and `#12`
//! (how a pull request is written) also finds "PR 12" and `pull/12`.

use std::ops::Range;

/// A query's words, lowercase and without repeats. Empty when nothing was
/// typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    words: Vec<String>,
    /// The words as they were typed, one space between them.
    phrase: String,
}

impl Words {
    /// The words of `query`, as it was typed.
    pub fn new(query: &str) -> Self {
        let lower = query.trim().to_lowercase();
        let mut typed = Vec::new();
        let mut rest = lower.as_str();
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            // An open quote runs to the end: it is still being typed.
            let (word, after) = match rest.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
                None => rest.split_at(rest.find(char::is_whitespace).unwrap_or(rest.len())),
            };
            rest = after;
            let word = match word.strip_prefix('#') {
                Some(number) if number.starts_with(|c: char| c.is_ascii_digit()) => number,
                _ => word,
            };
            if !word.trim().is_empty() {
                typed.push(word.to_owned());
            }
        }
        let phrase = typed.join(" ");
        let mut words: Vec<String> = Vec::new();
        for word in typed {
            if !words.contains(&word) {
                words.push(word);
            }
        }
        Self { words, phrase }
    }

    /// Whether there is nothing to look for.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// The characters to look for, spaces between words aside.
    pub fn chars(&self) -> usize {
        self.words.iter().map(|word| word.chars().count()).sum()
    }

    /// Each word, in the order typed.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.words.iter().map(String::as_str)
    }

    /// Whether every word is in `lower` (already lowercase).
    pub fn all_in(&self, lower: &str) -> bool {
        !self.is_empty() && self.iter().all(|word| find(lower, word, 0).is_some())
    }

    /// Whether `lower` has the words next to each other, as typed: a better
    /// match than one that has them apart.
    pub fn as_typed_in(&self, lower: &str) -> bool {
        self.words.len() < 2 || find(lower, &self.phrase, 0).is_some()
    }

    /// Every place in `text` that holds one of the words, in order and never
    /// overlapping: what a client marks. None when some of `text` changes its
    /// length with its case, so that places in the lowercase copy are not
    /// places in it.
    pub fn places(&self, text: &str) -> Vec<Range<usize>> {
        let lower = text.to_lowercase();
        if lower.len() != text.len() {
            return Vec::new();
        }
        let mut places: Vec<Range<usize>> = Vec::new();
        for word in self.iter() {
            let mut from = 0;
            while let Some(at) = find(&lower, word, from) {
                from = at + word.len();
                places.push(at..from);
            }
        }
        places.sort_by_key(|place| (place.start, std::cmp::Reverse(place.end)));
        let mut joined: Vec<Range<usize>> = Vec::new();
        for place in places {
            match joined.last_mut() {
                Some(last) if place.start < last.end => last.end = last.end.max(place.end),
                _ => joined.push(place),
            }
        }
        // The characters may still differ in length and only add up.
        joined
            .retain(|place| text.is_char_boundary(place.start) && text.is_char_boundary(place.end));
        joined
    }

    /// Where a piece of `lower` about `reach` bytes long shows the match best:
    /// where the words stand as typed, else where the most of them are near.
    pub fn best_place(&self, lower: &str, reach: usize) -> Option<usize> {
        /// Enough of a long text to find a good place in.
        const LOOKED_AT: usize = 64;
        if self.words.len() > 1 {
            if let Some(at) = find(lower, &self.phrase, 0) {
                return Some(at);
            }
        }
        let mut places: Vec<(usize, usize)> = Vec::new();
        for (n, word) in self.iter().enumerate() {
            let mut from = 0;
            for _ in 0..LOOKED_AT {
                let Some(at) = find(lower, word, from) else {
                    break;
                };
                places.push((at, n));
                from = at + word.len();
            }
        }
        places.sort_unstable();
        let near = |at: usize| {
            let within = places.iter().filter(|(p, _)| (at..at + reach).contains(p));
            let words: std::collections::BTreeSet<usize> = within.map(|(_, n)| *n).collect();
            words.len()
        };
        // The first of equals.
        places
            .iter()
            .map(|(at, _)| *at)
            .rev()
            .max_by_key(|at| near(*at))
    }
}

/// Where `word` first occurs in `lower` from byte `from` on (both lowercase),
/// whole numbers only (see the module docs).
fn find(lower: &str, word: &str, from: usize) -> Option<usize> {
    let digit_start = word.starts_with(|c: char| c.is_ascii_digit());
    let digit_end = word.ends_with(|c: char| c.is_ascii_digit());
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    lower
        .get(from..)?
        .match_indices(word)
        .map(|(at, _)| from + at)
        .find(|&at| {
            !(digit_start && digit(lower[..at].chars().next_back()))
                && !(digit_end && digit(lower[at + word.len()..].chars().next()))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(query: &str, text: &str) -> bool {
        Words::new(query).all_in(&text.to_lowercase())
    }

    #[test]
    fn words_match_in_any_order_and_case() {
        assert!(found("retry webhook", "The Webhook retry loop"));
        assert!(found("WEBHOOK  retr", "retrying the webhook"));
        assert!(!found("retry webhook", "the retry loop"));
        assert!(!found("", "anything"));
        assert!(!found("  ", "anything"));
        assert!(found("Été", "un ÉTÉ"));
    }

    #[test]
    fn quoted_words_stand_together() {
        assert!(found("\"retry webhook\"", "please retry webhook calls"));
        assert!(!found("\"retry webhook\"", "webhook retry"));
        assert!(found("\"webhook re", "webhook retry"), "still being typed");
        assert!(found("loop \"webhook retry\"", "a webhook retry loop"));
        assert!(Words::new("\"\"").is_empty());
        // Only one that opens a word is a quote.
        assert!(found("5\" screen", "a 5\" wide screen"));
    }

    #[test]
    fn numbers_match_whole() {
        assert!(found("proj-7", "see PROJ-7."));
        assert!(!found("proj-7", "see PROJ-71"));
        assert!(!found("42", "1423"));
        assert!(found("42", "v42x"));
        assert!(found("#12", "PR 12"));
        assert!(found("merge #12", "pull/12 to merge"));
        assert!(!found("#12", "#123"));
        assert!(found("#tag", "a #tag") && !found("#tag", "a tag"));
        // A later whole one counts.
        assert!(found("12", "123 and 12"));
    }

    #[test]
    fn places_are_in_order_and_never_overlap() {
        let words = Words::new("web webhook retry");
        assert_eq!(
            words.places("Retry the webhook, web"),
            [0..5, 10..17, 19..22]
        );
        assert_eq!(Words::new("aa").places("aaaa"), [0..2, 2..4]);
        // "İ" lowercases to more bytes than it has.
        assert!(Words::new("a").places("İ a").is_empty());
        assert_eq!(Words::new("é").places("É").first(), Some(&(0..2)));
    }

    #[test]
    fn the_best_place_has_the_most_words() {
        let text = "retry here. ................ then the webhook retry failed";
        let words = Words::new("retry webhook");
        assert_eq!(words.best_place(text, 20), text.find("webhook"));
        assert_eq!(words.best_place("so retry webhook", 20), Some(3));
        assert_eq!(words.best_place("none", 20), None);
        assert!(words.as_typed_in("a retry webhook b") && !words.as_typed_in(text));
        assert!(Words::new("retry").as_typed_in("anything"));
    }
}
