//! What a person typed into a search, and where it is in a text: one rule for
//! the engine (what was said), the hub (attached references) and the clients
//! (which mark the words they show).
//!
//! Every word must be in the text, in any order, each as part of a word or
//! whole. Case, accents, the kind of quotation mark, how much white space there
//! is and how Unicode spells a character do not matter ([`fold`]). Words in quotes stand together as
//! written. A word that starts or ends with a digit matches whole numbers only
//! on that side, so `proj-7` never finds `proj-71` and `42` never finds `1423`,
//! and `#12` (how a pull request is written) also finds "PR 12" and `pull/12`.

use std::ops::Range;

use unicode_normalization::char::{decompose_canonical, is_combining_mark};
use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};

/// `text` as words are looked for in it: lowercase, without accents, with plain
/// quotation marks and hyphens, one space for any white space and nothing for
/// what does not show (a soft hyphen, what joins an emoji). The same whether a
/// character is one code point or several (Unicode NFC), and for letters of
/// another width or in a ligature (NFKC). `m-next/js/search.js` does
/// the same. The engine's search index is made of this: a change here needs a
/// new `FORMAT` there (`store/chats/index.rs`).
pub fn fold(text: &str) -> String {
    fold_with(text, fold_ascii)
}

/// [`fold`] with another way for the parts that are plain ASCII.
fn fold_with(text: &str, fold_ascii: impl Fn(&str, &mut String)) -> String {
    let mut folded = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        // Most of what is searched is ASCII, and there is a lot of it.
        let ascii = { rest.bytes().position(|b| !b.is_ascii()) }.unwrap_or(rest.len());
        let (plain, after) = rest.split_at(match ascii {
            all if all == rest.len() => all,
            // The last one can have an accent after it.
            some => some.saturating_sub(1),
        });
        fold_ascii(plain, &mut folded);
        let plain_again = { after.bytes().enumerate().skip(1) }
            .zip(after.bytes().skip(2))
            .find(|((_, one), next)| one.is_ascii() && next.is_ascii())
            .map_or(after.len(), |((at, _), _)| at);
        let (other, after) = after.split_at(plain_again);
        let in_space = folded.ends_with(' ');
        fold_each(other, in_space, |_, c| folded.push(c));
        rest = after;
    }
    folded
}

/// [`fold`] of plain ASCII, after what is in `folded`.
fn fold_ascii(text: &str, folded: &mut String) {
    let mut in_space = folded.ends_with(' ');
    let plain = text.bytes().filter_map(|b| {
        let space = matches!(b, b'\t'..=b'\r' | b' ' | 0);
        let again = space && in_space;
        in_space = space;
        (!again).then(|| {
            if space {
                ' '
            } else {
                b.to_ascii_lowercase().into()
            }
        })
    });
    folded.extend(plain);
}

/// Each character of the folded text, and where in `text` it comes from.
/// `in_space`: what was before `text` ends with white space.
fn fold_each(text: &str, mut in_space: bool, mut push: impl FnMut(usize, char)) {
    let mut fold_one = |at: usize, c: char| {
        if is_invisible(c) || is_accent(c) {
            return;
        }
        // A NUL ends a text for others that read it.
        let space = c.is_whitespace() || c == '\0';
        if space && in_space {
            return;
        }
        in_space = space;
        if space {
            push(at, ' ');
        } else if c.is_ascii() {
            push(at, c.to_ascii_lowercase());
        } else {
            match c {
                '\u{2018}' | '\u{2019}' => push(at, '\''),
                '\u{201c}' | '\u{201d}' | '\u{201e}' => push(at, '"'),
                // Hyphens, dashes and the minus: who types has one key.
                '\u{58a}' | '\u{5be}' | '\u{2010}'..='\u{2015}' | '\u{2212}' => push(at, '-'),
                _ => c.to_lowercase().for_each(|c| match without_accents(c) {
                    Some('ß') => ['s', 's'].into_iter().for_each(|c| push(at, c)),
                    Some(c) => push(at, c),
                    None => {}
                }),
            }
        }
    };
    let mut rest = text.char_indices().peekable();
    while let Some((at, c)) = rest.next() {
        let mut end = at + c.len_utf8();
        while let Some((_, mark)) = rest.next_if(|(_, next)| joins_the_one_before(*next)) {
            end += mark.len_utf8();
        }
        let is_wide = |c| ('\u{fb00}'..='\u{ffef}').contains(&c) && !is_invisible(c);
        let character = &text[at..end];
        if character.contains(is_wide) {
            character.nfkc().for_each(|c| fold_one(at, c));
        } else if is_nfc_quick(character.chars()) == IsNormalized::Yes {
            character.chars().for_each(|c| fold_one(at, c));
        } else {
            character.nfc().for_each(|c| fold_one(at, c));
        }
    }
}

/// Whether `c` only says how the text around it is shown or broken: a soft
/// hyphen, zero-width characters, marks of direction, variation selectors and
/// the tags in a flag.
fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{61c}' | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{e0000}'..='\u{e0fff}')
}

/// Whether `c` can be all that is looked for: an emoji, a sign, or a letter of
/// a script in which one is a word.
pub fn stands_alone(c: char) -> bool {
    c >= '\u{2000}'
}

/// Whether `c` is part of the character before it: a mark, the vowel or end of
/// a Korean syllable, or a half-width Japanese voice mark.
fn joins_the_one_before(c: char) -> bool {
    match c {
        ..='\u{2ff}' => false,
        '\u{1160}'..='\u{11ff}' | '\u{ff9e}' | '\u{ff9f}' => true,
        c => is_combining_mark(c),
    }
}

fn is_accent(c: char) -> bool {
    ('\u{300}'..='\u{36f}').contains(&c)
}

/// `c`, or the letter under its accents; `None` for an accent by itself. Marks
/// of other scripts are no accents: they make another word.
fn without_accents(c: char) -> Option<char> {
    if is_accent(c) {
        return None;
    }
    let (mut letter, mut only_accents) = (c, true);
    let mut parts = 0;
    decompose_canonical(c, |part| {
        if parts == 0 {
            letter = part;
        } else {
            only_accents &= is_accent(part);
        }
        parts += 1;
    });
    if !only_accents {
        return Some(c);
    }
    Some(match letter {
        // Letters people without them on their keyboard type as these.
        'đ' => 'd',
        'ł' => 'l',
        'ø' => 'o',
        'ı' => 'i',
        // The Greek sigma that ends a word.
        'ς' => 'σ',
        letter => letter,
    })
}

/// A folded text that knows where in the whole one it is.
struct Folded<'a> {
    whole: &'a str,
    text: String,
    /// For each byte of `text`, where in `whole` its character begins.
    from: Vec<usize>,
}

impl<'a> Folded<'a> {
    fn new(whole: &'a str) -> Self {
        let (mut text, mut from) = (String::with_capacity(whole.len()), Vec::new());
        fold_each(whole, false, |at, c| {
            text.push(c);
            from.resize(text.len(), at);
        });
        Self { whole, text, from }
    }

    /// The place in the whole text of one in the folded one. An accent, and
    /// more white space, go with the character before, and one that is several
    /// here (`ß`) is in it as a whole.
    fn place(&self, place: Range<usize>) -> Range<usize> {
        let last = self.from[place.end - 1];
        let after = { self.from[place.end..].iter() }.find(|from| **from > last);
        self.from[place.start]..after.copied().unwrap_or(self.whole.len())
    }
}

/// Why a search for less than [`Words::is_enough`] found nothing.
pub const TOO_SHORT: &str = "Type at least two characters to search in chats.";

/// A query's words, folded and without repeats. Empty when nothing was typed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    words: Vec<String>,
    /// The words as they were typed, one space between them.
    phrase: String,
}

impl Words {
    /// The words of `query`, as it was typed.
    pub fn new(query: &str) -> Self {
        let folded = fold(query);
        let mut typed = Vec::new();
        let mut rest = folded.as_str();
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            // An open quote runs to the end: it is still being typed.
            let (word, after) = match rest.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
                None => rest.split_at(rest.find(' ').unwrap_or(rest.len())),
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

    /// Whether there is enough to look for: two characters, or one that
    /// [`stands_alone`]. Else a client shows [`TOO_SHORT`].
    pub fn is_enough(&self) -> bool {
        let mut chars = self.words.iter().flat_map(|word| word.chars());
        chars.clone().nth(1).is_some() || chars.any(stands_alone)
    }

    /// Each word, in the order typed.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.words.iter().map(String::as_str)
    }

    /// Whether every word is in `folded` (a text after [`fold`]).
    pub fn all_in(&self, folded: &str) -> bool {
        !self.is_empty() && self.iter().all(|word| find(folded, word, 0).is_some())
    }

    /// The same of a text before [`fold`], which it mostly does without.
    pub fn all_in_text(&self, text: &str) -> bool {
        // White space as it is: looking for more than one is what takes long.
        let folded = fold_with(text, |plain, folded| {
            let from = folded.len();
            folded.push_str(plain);
            folded[from..].make_ascii_lowercase();
        });
        let has = |part: &str| find(&folded, part, 0).is_some();
        !self.is_empty()
            && self.iter().flat_map(|word| word.split(' ')).all(has)
            // It only matters to words that have some themselves.
            && (!self.iter().any(|word| word.contains(' ')) || self.all_in(&fold(text)))
    }

    /// How well `folded`, which has every word, matches: more for words that
    /// stand next to each other as typed, and for ones that are words there and
    /// no part of one. From 0 to [`BEST_MATCH`].
    pub fn quality(&self, folded: &str) -> f64 {
        let typed = self.words.len() > 1 && find(folded, &self.phrase, 0).is_some();
        let words = if typed {
            std::slice::from_ref(&self.phrase)
        } else {
            &self.words
        };
        let ends = |word: &String| {
            // The best of its places: begins a word, and ends one too.
            let mut best = 0;
            let mut from = 0;
            while let Some(at) = find(folded, word, from) {
                from = at + word.len();
                let letter = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                let begins =
                    !(letter(folded[..at].chars().next_back()) && letter(word.chars().next()));
                let whole =
                    !(letter(folded[from..].chars().next()) && letter(word.chars().next_back()));
                best = best.max(usize::from(begins) + usize::from(begins && whole));
                if best == 2 {
                    break;
                }
            }
            best
        };
        let ends = words.iter().map(ends).min().unwrap_or(0);
        ends as f64
            + if typed || self.words.len() < 2 {
                2.0
            } else {
                0.0
            }
    }

    /// Every place in `text` that holds one of the words, in order and never
    /// overlapping: what a client marks.
    pub fn places(&self, text: &str) -> Vec<Range<usize>> {
        let folded = Folded::new(text);
        let mut places: Vec<Range<usize>> = Vec::new();
        for word in self.iter() {
            let mut from = 0;
            while let Some(at) = find(&folded.text, word, from) {
                from = at + word.len();
                places.push(at..from);
            }
        }
        let mut places: Vec<_> = places.into_iter().map(|at| folded.place(at)).collect();
        places.sort_by_key(|place| (place.start, std::cmp::Reverse(place.end)));
        let mut joined: Vec<Range<usize>> = Vec::new();
        for place in places {
            match joined.last_mut() {
                Some(last) if place.start < last.end => last.end = last.end.max(place.end),
                _ => joined.push(place),
            }
        }
        joined
    }

    /// Where a piece of `text` about `reach` bytes long shows the match best:
    /// where the words stand as typed, else where the most of them are near.
    pub fn best_place(&self, text: &str, reach: usize) -> Option<usize> {
        let folded = Folded::new(text);
        let at = self.best_folded_place(&folded.text, reach)?;
        Some(folded.from[at])
    }

    fn best_folded_place(&self, folded: &str, reach: usize) -> Option<usize> {
        /// Enough of a long text to find a good place in.
        const LOOKED_AT: usize = 64;
        if self.words.len() > 1 {
            if let Some(at) = find(folded, &self.phrase, 0) {
                return Some(at);
            }
        }
        let mut places: Vec<(usize, usize)> = Vec::new();
        for (n, word) in self.iter().enumerate() {
            let mut from = 0;
            for _ in 0..LOOKED_AT {
                let Some(at) = find(folded, word, from) else {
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

    /// The match in `text` with some text either side, on one line: what a
    /// search shows of a message.
    pub fn snippet(&self, text: &str) -> String {
        const BEFORE: usize = 48;
        const AFTER: usize = 120;
        let at = self.best_place(text, AFTER);
        let start = text.floor_char_boundary(at.unwrap_or(0).saturating_sub(BEFORE));
        let longest = self.iter().map(str::len).max().unwrap_or(0);
        let end = text.floor_char_boundary(at.unwrap_or(0) + longest + AFTER);
        let mut words = text[start..end].split_whitespace();
        let mut out = String::from(if start > 0 { "…" } else { "" });
        if let Some(first) = words.next() {
            out.push_str(first);
        }
        for word in words {
            out.push(' ');
            out.push_str(word);
        }
        if end < text.len() {
            out.push('…');
        }
        out
    }
}

/// The most [`Words::quality`] gives.
pub const BEST_MATCH: f64 = 4.0;

/// How high a match belongs in a list: how good it is, and less the longer ago
/// it was said. A day costs half a point, a month two and a half, a year four.
pub fn rank(quality: f64, days_ago: f64) -> f64 {
    quality - (1.0 + days_ago.max(0.0)).log2() / 2.0
}

/// Where `word` first occurs in `folded` from byte `from` on (both folded),
/// whole numbers only (see the module docs).
fn find(folded: &str, word: &str, from: usize) -> Option<usize> {
    let digit_start = word.starts_with(|c: char| c.is_ascii_digit());
    let digit_end = word.ends_with(|c: char| c.is_ascii_digit());
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut from = from;
    loop {
        let at = from + folded.get(from..)?.find(word)?;
        let inside = digit_start && digit(folded[..at].chars().next_back())
            || digit_end && digit(folded[at + word.len()..].chars().next());
        if !inside {
            return Some(at);
        }
        // The next may begin inside this one: "0.0" in "10.0.0.1".
        from = at + word.chars().next()?.len_utf8();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(query: &str, text: &str) -> bool {
        Words::new(query).all_in(&fold(text))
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
    fn accents_quotation_marks_and_white_space_do_not_matter() {
        assert!(found("ete", "un ÉTÉ") && found("été", "un ete"));
        // An accent of its own, as file names on a Mac have it.
        assert!(found("cafe\u{301}", "Café") && found("café", "CAFE\u{301}"));
        assert!(found("lodz", "Łódź") && found("istanbul", "İstanbul"));
        assert!(found("tieng viet", "Tiếng Việt") && found("ΟΔΟΣ", "οδος"));
        assert!(found("don't", "don’t") && found("“as typed”", "is it as typed?"));
        assert!(found("\"retry webhook\"", "retry\n   webhook"));
        assert!(found("после", "ПОСЛЕ") && found("елка", "Ёлка"));
        // Marks that are no accents make another word.
        assert!(!found("か", "が") && found("検索", "全文検索を作る"));
        assert!(!found("가", "각"));
        assert_eq!(fold("A\t \nb\0c"), "a b c");
    }

    #[test]
    fn a_character_is_the_same_however_it_is_spelled() {
        for text in [
            "한국어 검색",
            "データベースが壊れた",
            "آلمان مسؤول",
            "क़लम ज़रूर",
            "Tiếng Việt",
        ] {
            let taken_apart: String = text.nfd().collect();
            let in_one: String = text.nfc().collect();
            assert_eq!(fold(&in_one), fold(&taken_apart), "{text}");
            assert_eq!(fold(text), fold(&taken_apart), "{text}");
        }
        // Marks in another order.
        assert_eq!(fold("ba\u{5b4}\u{5bc}"), fold("ba\u{5bc}\u{5b4}"));
        assert!(found("abc123", "ＡＢＣ１２３") && found("ＡＢＣ１２３", "abc123"));
        assert!(found("ガード", "ｶﾞｰﾄﾞ") && found("office", "o\u{fb03}ce"));
        assert!(found("strasse", "Straße") && found("STRASSE", "STRAẞE"));
        assert!(found("straße", "Strasse"));
        // What stands for another number is none here.
        assert!(found("10", "10² m") && !found("102", "10² m"));
        assert!(!found("か", "か\u{3099}") && !found("가", "\u{1100}\u{1161}\u{11a8}"));
    }

    #[test]
    fn the_short_way_for_ascii_folds_the_same() {
        let parts = [
            "A", "b", " ", "\n\t", "\0", "\u{1c}", "\u{b}", "-", "é", "\u{301}", "\u{a0}",
        ]
        .into_iter()
        .chain(["\u{200b}", "\u{2011}", "搜", "ß", "\u{fb03}", "👩\u{200d}"]);
        let parts: Vec<&str> = parts.collect();
        let mut n = 7u64;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..9 {
                n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                text += parts[(n >> 40) as usize % parts.len()];
            }
            let mut whole = String::new();
            fold_each(&text, false, |_, c| whole.push(c));
            assert_eq!(fold(&text), whole, "{text:?}");
        }
    }

    #[test]
    fn a_text_is_looked_through_the_same_with_and_without_folding_it() {
        let parts = [
            "A", "b", "1", "2", " ", "\n\t", "\0", "\u{1c}", "-", "é", "ß", "\u{2013}", "\u{200b}",
            "\u{a0}", "\u{301}", "\u{ff12}", "搜",
        ];
        let words = [
            "a",
            "ab",
            "12",
            "1",
            "a-b",
            "\"a b\"",
            "\"1 2\" b",
            "b 2",
            "é",
            "2a",
            "a搜",
            "\" b\"",
            "ss",
        ];
        let words = words.map(Words::new);
        let mut n = 7u64;
        let (mut yes, mut no) = (0, 0);
        for _ in 0..50_000 {
            let mut text = String::new();
            for _ in 0..8 {
                n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                text += parts[(n >> 40) as usize % parts.len()];
            }
            for words in &words {
                let found = words.all_in(&fold(&text));
                assert_eq!(words.all_in_text(&text), found, "{words:?} in {text:?}");
                *(if found { &mut yes } else { &mut no }) += 1;
            }
        }
        assert!(yes > 10_000 && no > 10_000);
    }

    #[test]
    fn what_looks_like_a_hyphen_is_one() {
        for hyphen in "-\u{58a}\u{5be}\u{2010}\u{2011}\u{2012}\u{2013}\u{2014}\u{2015}\u{2212}\u{fe63}\u{ff0d}".chars() {
            let text = format!("a re{hyphen}index of it");
            assert!(found("re-index", &text), "{hyphen:?}");
            assert!(found(&format!("re{hyphen}index"), "re-index"), "{hyphen:?}");
        }
        // What is not typed with the hyphen's key.
        assert!(!found("a-b", "a_b") && !found("a-b", "a~b"));
    }

    #[test]
    fn what_cannot_be_seen_does_not_matter() {
        let between = "\u{ad}\u{61c}\u{180e}\u{200b}\u{200c}\u{200d}\u{200e}\u{202a}\u{2060}\u{fe0e}\u{fe0f}\u{feff}\u{e0067}";
        for hidden in between.chars() {
            let text = format!("the web{hidden}hook");
            assert!(found("webhook", &text), "{hidden:?}");
            assert!(found(&format!("web{hidden}hook"), "webhook"), "{hidden:?}");
            let places = Words::new("webhook").places(&text);
            assert_eq!(places, vec![4..text.len()], "{hidden:?}");
            assert!(Words::new(&hidden.to_string()).is_empty(), "{hidden:?}");
        }
        assert!(found("❤", "I ❤\u{fe0f} it") && found("❤\u{fe0f}", "I ❤ it"));
        assert!(found("👩", "👩\u{200d}💻") && found("👩\u{200d}💻", "a 👩\u{200d}💻"));
        assert!(found("میروم", "می\u{200c}روم"));
    }

    #[test]
    fn two_characters_are_enough_and_one_that_can_be_a_word() {
        for enough in ["ab", "a b", "7b", "搜", "が", "각", "👩", "❤\u{fe0f}", "→"] {
            assert!(Words::new(enough).is_enough(), "{enough}");
        }
        for less in ["", " ", "a", "é", "7", "\"a", "#1", "-", "\u{200b}a", "я"] {
            assert!(!Words::new(less).is_enough(), "{less}");
        }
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
        // A later whole one counts, also one that begins in the one before.
        assert!(found("12", "123 and 12"));
        assert!(found("0.0", "10.0.0.1") && !found("0.0", "10.0"));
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
        assert_eq!(Words::new("a").places("İ a").first(), Some(&(3..4)));
        assert_eq!(Words::new("e").places("É").first(), Some(&(0..2)));
        assert_eq!(
            Words::new("cafe").places("un cafe\u{301} noir").first(),
            Some(&(3..9))
        );
        assert_eq!(
            Words::new("\"a b\"").places("x a \n b").first(),
            Some(&(2..7))
        );
        let marked = |query: &str, text: &str| -> Vec<String> {
            let places = Words::new(query).places(text).into_iter();
            places.map(|place| text[place].to_owned()).collect()
        };
        assert_eq!(marked("stras", "die Straße"), ["Straß"]);
        assert_eq!(marked("se s", "Straße"), ["S", "ße"]);
        assert_eq!(marked("s", "ß"), ["ß"]);
        assert_eq!(
            marked("각", "x \u{1100}\u{1161}\u{11a8}."),
            ["\u{1100}\u{1161}\u{11a8}"]
        );
        assert_eq!(marked("ガー", "aｶﾞｰﾄﾞ"), ["ｶﾞｰ"]);
        assert_eq!(marked("fi", "o\u{fb03}ce"), ["\u{fb03}"]);
    }

    #[test]
    fn the_best_place_has_the_most_words() {
        let text = "retry here. ................ then the webhook retry failed";
        let words = Words::new("retry webhook");
        assert_eq!(words.best_place(text, 20), text.find("webhook"));
        assert_eq!(words.best_place("so retry webhook", 20), Some(3));
        assert_eq!(words.best_place("none", 20), None);
        assert_eq!(words.best_place("Ça  ne retry\nwebhook", 20), Some(8));
    }

    #[test]
    fn words_as_typed_and_whole_ones_match_better() {
        let quality = |query: &str, text: &str| Words::new(query).quality(&fold(text));
        assert_eq!(quality("port", "the port"), BEST_MATCH);
        assert!(quality("port", "the port") > quality("port", "the ports"));
        assert!(quality("port", "the ports") > quality("port", "the report"));
        assert!(quality("port", "a report on the port") == BEST_MATCH);
        assert!(quality("user_name", "get_user_name()") == BEST_MATCH);
        assert!(quality("c++", "in C++17") == BEST_MATCH);
        assert!(quality("a b", "a b") > quality("a b", "b a"));
        assert!(quality("a b", "b a") == quality("a b", "a or b"));
        // What was said long ago has to match better to come first.
        assert!(rank(BEST_MATCH, 7.0) > rank(2.0, 0.0));
        assert!(rank(BEST_MATCH, 365.0) < rank(2.0, 0.0));
    }

    #[test]
    fn a_snippet_shows_the_match_on_one_line() {
        let text = format!(
            "{}the needle\n is here{}",
            "x ".repeat(100),
            " y".repeat(200)
        );
        let snippet = Words::new("needle").snippet(&text);
        assert!(
            snippet.starts_with("…x") && snippet.ends_with('…'),
            "{snippet}"
        );
        assert!(snippet.contains("the needle is here"), "{snippet}");
        assert_eq!(Words::new("été").snippet("un ete"), "un ete");
        assert_eq!(Words::new("x").snippet(""), "");
        let wide = "é".repeat(300) + "needle" + &"é".repeat(300);
        assert!(Words::new("needle").snippet(&wide).contains("éneedleé"));
    }
}
