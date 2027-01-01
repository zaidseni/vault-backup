//! Words against file names: what the search box finds, how well each file
//! fits, which letters to mark, and the nearest spelling when nothing fits.
//! Capitals, accents and what stands between words (spaces, dashes, dots)
//! make no difference.

use icu_normalizer::properties::{CanonicalCombiningClassMapBorrowed, CanonicalDecompositionBorrowed, Decomposed};
use std::cmp::Ordering;
use std::collections::HashMap;

/// A word of its own in the file name, part of one there, or only in the folder.
const WHOLE: u32 = 3;
const PART: u32 = 2;
const FOLDER: u32 = 1;
/// From this length on, letters may run over the gap between two words also
/// when the last word is not finished ("dragonba" finds "Dragon Ball").
const LONG: usize = 4;

/// `c` in lower case and without its accents, one or more letters; none for
/// an accent that stands by itself.
fn plain(c: char, out: &mut impl FnMut(char)) {
    if c.is_ascii() {
        return out(if c == '\\' { '/' } else { c.to_ascii_lowercase() });
    }
    match c {
        'ß' | 'ẞ' => return ['s', 's'].into_iter().for_each(out),
        'æ' | 'Æ' => return ['a', 'e'].into_iter().for_each(out),
        'œ' | 'Œ' => return ['o', 'e'].into_iter().for_each(out),
        'ø' | 'Ø' => return out('o'),
        'đ' | 'Đ' | 'ð' | 'Ð' => return out('d'),
        'ł' | 'Ł' => return out('l'),
        'ı' => return out('i'),
        _ => {}
    }
    let base = match CanonicalDecompositionBorrowed::new().decompose(c) {
        Decomposed::Expansion(a, _) => return plain(a, out), // what follows is an accent
        Decomposed::Singleton(a) => a,
        Decomposed::Default => c,
    };
    if CanonicalCombiningClassMapBorrowed::new().get_u8(base) == 0 {
        base.to_lowercase().for_each(out);
    }
}

fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    s.chars().for_each(|c| plain(c, &mut |p| out.push(p)));
    out
}

/// Part of a word; `/` stays, so that folders are never run together.
fn joins(c: char) -> bool {
    c.is_alphanumeric() || c == '/'
}

/// One path, folded. Filled again for every file, to keep the room it took.
#[derive(Default)]
pub struct Folded {
    /// Every letter, and where it stands in the path (UTF-16, as the page counts).
    all: Vec<char>,
    at: Vec<u32>,
    /// Only what words are made of, as places in `all`.
    tight: Vec<u32>,
    letters: Vec<char>,
    /// Length of the path in UTF-16.
    len: u32,
    /// Where the file name starts in `all`.
    name: usize,
}

impl Folded {
    pub fn set(&mut self, path: &str) {
        self.all.clear();
        self.at.clear();
        self.tight.clear();
        self.letters.clear();
        self.name = 0;
        let mut at = 0u32;
        for c in path.chars() {
            plain(c, &mut |p| {
                if joins(p) {
                    self.tight.push(self.all.len() as u32);
                    self.letters.push(p);
                }
                self.all.push(p);
                self.at.push(at);
                if p == '/' {
                    self.name = self.all.len();
                }
            });
            at += c.len_utf16() as u32;
        }
        self.len = at;
    }

    fn starts(&self, i: usize) -> bool {
        i == 0 || !self.all[i - 1].is_alphanumeric()
    }
    fn ends(&self, i: usize) -> bool {
        i + 1 == self.all.len() || !self.all[i + 1].is_alphanumeric()
    }

    /// Places `from..=to` of `all`, as the page counts.
    fn span(&self, from: usize, to: usize) -> (u32, u32) {
        let end = self.at[to + 1..].iter().copied().find(|a| *a > self.at[to]).unwrap_or(self.len);
        (self.at[from], end)
    }
}

/// One word, or several in quotes, to look for.
#[derive(Debug, Clone, PartialEq)]
struct Term {
    /// Folded, as typed.
    typed: Vec<char>,
    /// Only what words are made of; empty when it has to be there as typed.
    tight: Vec<char>,
    /// Where it stands in what was typed (bytes); `plain` for a bare word.
    place: (usize, usize),
    bare: bool,
}

fn places<'a>(hay: &'a [char], needle: &'a [char]) -> impl Iterator<Item = usize> + 'a {
    let first = needle.first().copied();
    (0..(hay.len() + 1).saturating_sub(needle.len())).filter(move |i| Some(hay[*i]) == first && hay[*i..*i + needle.len()] == *needle)
}

impl Term {
    fn new(text: &str, place: (usize, usize), bare: bool) -> Option<Term> {
        let typed: Vec<char> = fold(text).chars().collect();
        // ".jpg" means the dot; "S.W." does not.
        let tight = if typed.first() == Some(&'.') { Vec::new() } else { typed.iter().copied().filter(|c| joins(*c)).collect() };
        (!typed.is_empty()).then_some(Term { typed, tight, place, bare })
    }

    /// Every place it is found at, as `from..=to` in `f.all`.
    fn each(&self, f: &Folded, mut found: impl FnMut(usize, usize) -> bool) {
        for i in places(&f.all, &self.typed) {
            if found(i, i + self.typed.len() - 1) {
                return;
            }
        }
        if self.tight.is_empty() {
            return;
        }
        for i in places(&f.letters, &self.tight) {
            let (from, to) = (f.tight[i] as usize, f.tight[i + self.tight.len() - 1] as usize);
            // Over a gap only from the start of a word: "cv" is not in "music video".
            let gap = to - from + 1 > self.tight.len();
            if gap && !(f.starts(from) && (self.tight.len() >= LONG || f.ends(to))) {
                continue;
            }
            if found(from, to) {
                return;
            }
        }
    }

    /// How well it fits, 0 when it is not there.
    fn fit(&self, f: &Folded) -> u32 {
        let mut best = 0;
        self.each(f, |from, to| {
            best = best.max(if from < f.name { FOLDER } else if f.starts(from) && f.ends(to) { WHOLE } else { PART });
            best == WHOLE
        });
        best
    }
}

/// What was typed: words to find, and words (`-word`) to leave out.
#[derive(Debug, Default, Clone)]
pub struct Words {
    want: Vec<Term>,
    not: Vec<Term>,
}

const QUOTES: [char; 3] = ['"', '“', '”'];

impl Words {
    pub fn read(query: &str) -> Words {
        let mut out = Words::default();
        let mut rest = query;
        loop {
            rest = rest.trim_start();
            let Some(first) = rest.chars().next() else { break };
            let from = query.len() - rest.len();
            let without = first == '-' && rest[1..].chars().next().is_some_and(|c| !c.is_whitespace() && c != '-');
            let body = if without { &rest[1..] } else { rest };
            let quote = body.chars().next().filter(|c| QUOTES.contains(c));
            let (text, len) = match quote {
                // A quote that is not closed yet runs to the end.
                Some(q) => {
                    let inner = &body[q.len_utf8()..];
                    match inner.char_indices().find(|(_, c)| QUOTES.contains(c)) {
                        Some((i, c)) => (&inner[..i], q.len_utf8() + i + c.len_utf8()),
                        None => (inner, body.len()),
                    }
                }
                None => {
                    let n = body.find(char::is_whitespace).unwrap_or(body.len());
                    (&body[..n], n)
                }
            };
            let to = from + usize::from(without) + len;
            if let Some(t) = Term::new(text.trim(), (from, to), quote.is_none()) {
                if without { out.not.push(t) } else { out.want.push(t) }
            }
            rest = &query[to..];
        }
        // "Artist - Song": the dash by itself says nothing next to real words.
        if out.want.iter().any(|t| !t.tight.is_empty()) {
            out.want.retain(|t| !t.tight.is_empty() || t.typed.iter().any(|c| c.is_alphanumeric()));
        }
        out
    }

    /// Nothing to find by: every file fits alike.
    pub fn is_empty(&self) -> bool {
        self.want.is_empty()
    }

    /// How well a path fits, higher is better; None when it does not.
    pub fn fit(&self, f: &Folded) -> Option<u32> {
        let mut sum = 0;
        for t in &self.want {
            match t.fit(f) {
                0 => return None,
                n => sum += n,
            }
        }
        (!self.not.iter().any(|t| t.fit(f) > 0)).then_some(sum)
    }

    /// The letters to mark, `[from, to)` as the page counts them.
    pub fn marks(&self, f: &Folded) -> Vec<(u32, u32)> {
        let mut all: Vec<(u32, u32)> = Vec::new();
        for t in &self.want {
            t.each(f, |from, to| {
                all.push(f.span(from, to));
                false
            });
        }
        all.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::new();
        for (a, b) in all {
            match out.last_mut() {
                Some(l) if a <= l.1 => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        out
    }
}

// ------------------------------------------------------ did you mean

/// Letters to change, add, drop or swap to get from one word to the other;
/// None when it is more than `most`.
fn apart(a: &[char], b: &[char], most: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > most {
        return None;
    }
    let mut before: Vec<usize> = Vec::new();
    let mut last: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let same = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (last[j - 1] + same).min(last[j] + 1).min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        if row.iter().min().is_some_and(|m| *m > most) {
            return None;
        }
        before = std::mem::replace(&mut last, row);
    }
    Some(last[b.len()]).filter(|d| *d <= most)
}

/// The words of the files searched, to find a near spelling among.
pub struct Nearest<'a> {
    words: &'a Words,
    seen: Vec<bool>,
    /// Folded word -> files it is in, and how it is written there.
    known: HashMap<String, (usize, String)>,
}

impl<'a> Nearest<'a> {
    pub fn new(words: &'a Words) -> Self {
        Nearest { words, seen: vec![false; words.want.len()], known: HashMap::new() }
    }

    pub fn add(&mut self, path: &str, f: &Folded) {
        for (t, seen) in self.words.want.iter().zip(self.seen.iter_mut()) {
            *seen = *seen || t.fit(f) > 0;
        }
        // An accent that stands by itself belongs to the letter before it.
        for w in path.split(|c: char| !c.is_alphanumeric() && CanonicalCombiningClassMapBorrowed::new().get_u8(c) == 0).filter(|w| w.len() >= LONG) {
            self.known.entry(fold(w)).or_insert_with(|| (0, w.to_lowercase())).0 += 1;
        }
    }

    /// What was typed, with each word that is nowhere put right; None when
    /// there is none, or no near one.
    pub fn instead(&self, query: &str) -> Option<String> {
        let mut out = query.to_string();
        let mut changed = false;
        for (t, seen) in self.words.want.iter().zip(&self.seen).rev() {
            if *seen {
                continue;
            }
            // A number that is not there is not a slip of the finger.
            if !t.bare || t.tight.len() < LONG || t.tight != t.typed || t.tight.iter().any(|c| !c.is_alphabetic()) {
                return None;
            }
            let most = if t.tight.len() >= 2 * LONG { 2 } else { 1 };
            let best = self
                .known
                .iter()
                .filter(|(w, _)| w.chars().all(char::is_alphabetic))
                .filter_map(|(w, (n, shown))| Some((apart(&t.tight, &w.chars().collect::<Vec<_>>(), most)?, std::cmp::Reverse(*n), w, shown)))
                .min()?;
            out.replace_range(t.place.0..t.place.1, best.3);
            changed = true;
        }
        changed.then_some(out)
    }
}

// ------------------------------------------------------------- the order

/// Like Explorer: capitals and accents aside, and numbers by their value.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let run = |s: &[u8], from: usize| {
                let end = from + s[from..].iter().take_while(|c| c.is_ascii_digit()).count();
                (from + s[from..end].iter().take_while(|c| **c == b'0').count(), end)
            };
            let ((ai, ae), (bi, be)) = (run(a, i), run(b, j));
            let o = (ae - ai).cmp(&(be - bi)).then_with(|| a[ai..ae].cmp(&b[bi..be]));
            if o != Ordering::Equal {
                return o;
            }
            (i, j) = (ae, be);
        } else {
            let o = a[i].cmp(&b[j]);
            if o != Ordering::Equal {
                return o;
            }
            (i, j) = (i + 1, j + 1);
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

/// What `natural` compares: folded, with nothing else changed.
pub fn order_key(s: &str) -> String {
    fold(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(query: &str, path: &str) -> Option<u32> {
        let mut f = Folded::default();
        f.set(path);
        Words::read(query).fit(&f)
    }

    /// The path with what is marked in brackets, cut the way the page does.
    fn marked(query: &str, path: &str) -> String {
        let mut f = Folded::default();
        f.set(path);
        let units: Vec<u16> = path.encode_utf16().collect();
        let (mut out, mut at) = (String::new(), 0);
        for (a, b) in Words::read(query).marks(&f) {
            let (a, b) = (a as usize, b as usize);
            out += &String::from_utf16(&units[at..a]).unwrap();
            out += &format!("[{}]", String::from_utf16(&units[a..b]).unwrap());
            at = b;
        }
        out + &String::from_utf16(&units[at..]).unwrap()
    }

    #[test]
    fn spelling_differences_do_not_matter() {
        for (q, p) in [
            ("dragonball", "Videos/Dragon Ball/01.mkv"),
            ("dragon ball", "Videos/DragonBall/01.mkv"),
            ("dragonba", "Videos/Dragon Ball/01.mkv"),
            ("spiderman", "Movies/Spider-Man 2.mkv"),
            ("spider-man", "Movies/spiderman.mkv"),
            ("spider-man", "Movies/Spider Man.mkv"),
            ("procuracao", "Documents/Procuração.pdf"),
            ("procuração", "Documents/PROCURACAO.pdf"),
            ("procuracao", "Documents/Procurac\u{327}a\u{303}o.pdf"), // as a Mac writes it
            ("STRASSE", "Maps/Straße.pdf"),
            ("formacao 2024", "Work/2024/plano de formação.docx"),
            ("the.last.samurai", "Movies/The Last Samurai (2003).mkv"),
            ("s05e03", "Series/House/S05 E03.mkv"),
            ("cv.pdf", "Documents/mycv.pdf"),
            (".pdf", "Documents/a.pdf"),
            ("100%", "Music/100% pure.mp3"),
            ("Artist - Song", "Music/Artist_Song.mp3"),
            ("movies/matrix", "Movies/Matrix.mkv"),
            ("movies\\matrix", "Movies/Matrix.mkv"),
            ("سيرة", "Documents/سيرة ذاتية.pdf"),
        ] {
            assert!(fit(q, p).is_some(), "{q} finds {p}");
        }
    }

    #[test]
    fn letters_of_two_words_are_not_run_together_by_chance() {
        for (q, p) in [
            ("cv", "Music/Comic Video.mp4"),
            ("cv", "Music Videos/a.mp4"),
            ("nball", "Videos/Dragon Ball.mkv"),
            ("starwars", "Star/Wars.mkv"), // two folders are two things
            (".pdf", "Documents/pdf list.txt"),
            ("matrix 1999", "Movies/Matrix.mkv"),
        ] {
            assert_eq!(fit(q, p), None, "{q} does not find {p}");
        }
        assert!(fit("cv", "Documents/C.V. 2020.pdf").is_some(), "but both words whole are");
    }

    #[test]
    fn quotes_keep_words_together_and_a_dash_leaves_out() {
        let (a, b) = ("Movies/Star Wars.mkv", "Movies/Wars of a Star.mkv");
        assert!(fit("star wars", a).is_some() && fit("star wars", b).is_some());
        assert!(fit("\"star wars\"", a).is_some() && fit("\"star wars\"", b).is_none());
        assert!(fit("“star wars”", a).is_some() && fit("\"star wa", a).is_some() && fit("\"star wa", b).is_none());
        assert!(fit("star -wars", a).is_none());
        assert!(fit("star -trailer", a).is_some());
        assert!(fit("star -\"of a\"", a).is_some() && fit("star -\"of a\"", b).is_none());
        assert!(fit("star -", a).is_some(), "a dash still being typed changes nothing");
        assert!(Words::read("  ").is_empty() && Words::read("\"\"").is_empty() && Words::read("-star").is_empty());
        assert!(fit("_", "a_b.txt").is_some() && fit("_", "ab.txt").is_none(), "a sign by itself is looked for as it is");
    }

    #[test]
    fn a_word_in_the_name_beats_part_of_one_and_that_beats_the_folder() {
        let (whole, part, folder) = (fit("love", "Music/Love Song.mp3"), fit("love", "Music/Gloves.mp3"), fit("love", "Love/01.mp3"));
        assert!(whole > part && part > folder && folder.is_some());
        assert_eq!(fit("love", "Love/Love.mp3"), whole, "the best place counts");
        assert_eq!(fit("spiderman", "Spider-Man.mkv"), Some(WHOLE));
    }

    #[test]
    fn marks_what_was_found_as_it_is_written() {
        assert_eq!(marked("star wars", "Movies/Star Wars Collection/Star Wars (1977).mkv"), "Movies/[Star] [Wars] Collection/[Star] [Wars] (1977).mkv");
        assert_eq!(marked("dragonball", "Dragon Ball/Dragon.Ball.01.mkv"), "[Dragon Ball]/[Dragon.Ball].01.mkv");
        assert_eq!(marked("procuracao", "A/Procuração.pdf"), "A/[Procuração].pdf");
        assert_eq!(marked("procuracao", "Procurac\u{327}a\u{303}o.pdf"), "[Procurac\u{327}a\u{303}o].pdf");
        assert_eq!(marked("strasse", "Straße 1"), "[Straße] 1");
        assert_eq!(marked("stras", "Straße"), "[Straß]e", "half of one letter marks all of that letter");
        assert_eq!(marked("pai", "👨‍👩‍👧 pai.jpg"), "👨‍👩‍👧 [pai].jpg", "counted like the page does");
        assert_eq!(marked("star tar", "Start"), "[Star]t", "what overlaps is one mark");
        assert_eq!(marked("a -b", "a"), "[a]");
        assert_eq!(marked("", "a"), "a");
    }

    #[test]
    fn a_near_spelling_is_offered_only_for_a_slip() {
        let paths = ["Docs/Passport.pdf", "Docs/passport scan.pdf", "Docs/Certificado.pdf", "Docs/Procuração.pdf", "Docs/House S05E03.mkv"];
        let instead = |q: &str| {
            let w = Words::read(q);
            let mut n = Nearest::new(&w);
            let mut f = Folded::default();
            for p in paths {
                f.set(p);
                n.add(p, &f);
            }
            n.instead(q)
        };
        assert_eq!(instead("passaport").as_deref(), Some("passport"));
        assert_eq!(instead("pasport scan").as_deref(), Some("passport scan"));
        assert_eq!(instead("scan passprot -old").as_deref(), Some("scan passport -old"));
        assert_eq!(instead("certficado").as_deref(), Some("certificado"));
        assert_eq!(instead("procurasao").as_deref(), Some("procuração"));
        assert_eq!(instead("invoice"), None);
        assert_eq!(instead("s05e04"), None, "another number is another thing");
        assert_eq!(instead("passport certificado"), None, "both are there, in no one file");
        assert_eq!(instead("cet"), None, "too short to tell");
    }

    #[test]
    fn counts_the_letters_between_two_words() {
        let d = |a: &str, b: &str| apart(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>(), 2);
        assert_eq!((d("abcd", "abcd"), d("abcd", "abdc"), d("abcd", "abc"), d("abcd", "xbcy"), d("abcd", "wxyz")), (Some(0), Some(1), Some(1), Some(2), None));
    }

    #[test]
    fn numbers_sort_by_value() {
        let mut v = vec!["e10", "e2", "e1", "e02b", "e", "f"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["e", "e1", "e2", "e02b", "e10", "f"]);
    }
}
