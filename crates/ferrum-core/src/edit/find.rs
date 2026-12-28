//! Searches a file of any size, part by part. The parts overlap, so that a
//! match on the edge of two is found.

use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use super::bytes::{Bytes, IN_MEMORY};
use super::document::{Content, MOST_PIECES, Reading};
use super::encoding::put;
use super::hex::{self, Want};
use super::rows::Layout;

/// Read at once.
const PART: u64 = 1024 * 1024;

/// Text in the bytes of an encoding, or bytes.
#[derive(Debug, Clone)]
pub struct Finder {
    /// The ways to write each character: with a capital letter and without.
    parts: Vec<Vec<Vec<Want>>>,
    /// The bytes that a match can start with.
    first: Box<[bool; 256]>,
    longest: u64,
    /// `None` for bytes, which are looked for wherever they are.
    reading: Option<Reading>,
}

impl Finder {
    pub fn text(text: &str, case: bool, reading: Reading) -> Result<Self, String> {
        let encoding = reading.encoding;
        let one = |c: char| {
            let mut ways = Vec::new();
            let mut add = |c: char| {
                let mut bytes = Vec::new();
                if put(encoding, c, &mut bytes) {
                    let want: Vec<Want> = bytes.into_iter().map(|b| (0xFF, b)).collect();
                    if !ways.contains(&want) {
                        ways.push(want);
                    }
                }
            };
            add(c);
            if !case {
                let lower: Vec<char> = c.to_lowercase().collect();
                let upper: Vec<char> = c.to_uppercase().collect();
                for other in [lower, upper] {
                    if let [only] = other[..] {
                        add(only);
                    }
                }
            }
            if ways.is_empty() {
                return Err(format!("{} has no character “{c}”", encoding.label()));
            }
            Ok(ways)
        };
        let parts = text.chars().map(one).collect::<Result<_, _>>()?;
        Self::new(parts, Some(reading))
    }

    /// Bytes as `48 8B ?? 00`.
    pub fn bytes(text: &str) -> Result<Self, String> {
        let wants = hex::pattern(text)?;
        if wants.iter().all(|(mask, _)| *mask == 0) {
            return Err("At least one digit has to be known".into());
        }
        let parts = wants.into_iter().map(|want| vec![vec![want]]).collect();
        Self::new(parts, None)
    }

    fn new(parts: Vec<Vec<Vec<Want>>>, reading: Option<Reading>) -> Result<Self, String> {
        let mut first = Box::new([false; 256]);
        let ways = parts.first().ok_or("There is nothing to look for")?;
        for (byte, can) in first.iter_mut().enumerate() {
            *can = ways
                .iter()
                .any(|way| byte as u8 & way[0].0 == way[0].1 & way[0].0);
        }
        let longest = |ways: &Vec<Vec<Want>>| ways.iter().map(Vec::len).max().unwrap_or(0) as u64;
        Ok(Self {
            longest: parts.iter().map(longest).sum(),
            parts,
            first,
            reading,
        })
    }

    /// The length of a match at the start of `bytes`.
    fn matches(&self, bytes: &[u8]) -> Option<usize> {
        let mut at = 0;
        for ways in &self.parts {
            at += ways.iter().find_map(|way| {
                let here = bytes.get(at..at + way.len())?;
                let fits = |(byte, want): (&u8, &Want)| byte & want.0 == want.1 & want.0;
                here.iter().zip(way).all(fits).then_some(way.len())
            })?;
        }
        Some(at)
    }

    /// Whether a character starts there: the second half of one can look
    /// like another.
    fn whole(&self, content: &Content, at: u64) -> bool {
        let Some(reading) = self.reading else {
            return true;
        };
        let encoding = reading.encoding;
        if at < reading.start || !(at - reading.start).is_multiple_of(encoding.unit() as u64) {
            return false;
        }
        !encoding.is_double() || Layout::plain(encoding, reading.start).character(content, at) == at
    }

    /// Whether this range is a match.
    pub fn is_match(&self, content: &Content, range: &Range<u64>) -> bool {
        let count = range.end - range.start;
        count > 0
            && count <= self.longest
            && self.whole(content, range.start)
            && Bytes::read(content, range.start, count as usize)
                .is_ok_and(|bytes| self.matches(&bytes) == Some(bytes.len()))
    }

    /// All matches, which do not overlap. `None` when it was stopped.
    pub fn find_all(
        &self,
        content: &Content,
        cancel: &AtomicBool,
    ) -> io::Result<Option<Vec<Range<u64>>>> {
        self.find_all_in_parts(content, cancel, PART)
    }

    fn find_all_in_parts(
        &self,
        content: &Content,
        cancel: &AtomicBool,
        size: u64,
    ) -> io::Result<Option<Vec<Range<u64>>>> {
        use super::bytes::Source;
        let len = Bytes::len(content);
        // What is in memory can be replaced however often it is there.
        let most = if len > IN_MEMORY {
            MOST_PIECES
        } else {
            usize::MAX
        };
        let mut found: Vec<Range<u64>> = Vec::new();
        let (mut start, mut free) = (0, 0);
        let mut buf = Vec::new();
        while start < len {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let end = len.min(start + size);
            buf.resize(((end + self.longest - 1).min(len) - start) as usize, 0);
            content.read_at(start, &mut buf)?;
            for at in 0..(end - start) as usize {
                let here = start + at as u64;
                if here < free || !self.first[usize::from(buf[at])] {
                    continue;
                }
                let Some(count) = self.matches(&buf[at..]) else {
                    continue;
                };
                if self.whole(content, here) {
                    free = here + count as u64;
                    found.push(here..free);
                    if found.len() > most {
                        let why = format!("more than {most} places in a file of this size");
                        return Err(io::Error::other(why));
                    }
                }
            }
            start = end;
        }
        Ok(Some(found))
    }

    /// The first match that starts at `from` or after it, or the last one
    /// that starts before it. `None` also when it was stopped.
    pub fn find(
        &self,
        content: &Content,
        from: u64,
        backward: bool,
        cancel: &AtomicBool,
    ) -> io::Result<Option<Range<u64>>> {
        self.find_in_parts(content, from, backward, cancel, PART)
    }

    fn find_in_parts(
        &self,
        content: &Content,
        from: u64,
        backward: bool,
        cancel: &AtomicBool,
        size: u64,
    ) -> io::Result<Option<Range<u64>>> {
        use super::bytes::Source;
        let len = Bytes::len(content);
        let from = from.min(len);
        let mut left = if backward { 0..from } else { from..len };
        let mut buf = Vec::new();
        while !left.is_empty() && !cancel.load(Ordering::Relaxed) {
            let part = if backward {
                left.end.saturating_sub(size)..left.end
            } else {
                left.start..left.end.min(left.start + size)
            };
            buf.resize(
                (part.end + self.longest - 1).min(len) as usize - part.start as usize,
                0,
            );
            content.read_at(part.start, &mut buf)?;
            let count = (part.end - part.start) as usize;
            let test = |&at: &usize| {
                self.first[usize::from(buf[at])]
                    && self.matches(&buf[at..]).is_some()
                    && self.whole(content, part.start + at as u64)
            };
            let hit = if backward {
                (0..count).rev().find(test)
            } else {
                (0..count).find(test)
            };
            if let Some(at) = hit {
                let start = part.start + at as u64;
                let count = self.matches(&buf[at..]).unwrap_or(0) as u64;
                return Ok(Some(start..start + count));
            }
            if backward {
                left.end = part.start;
            } else {
                left.start = part.end;
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::super::bytes::Memory;
    use super::super::document::Document;
    use super::super::encoding::Encoding;
    use super::super::encoding::encode;
    use super::*;
    use std::sync::Arc;

    fn all(finder: &Finder, bytes: Vec<u8>, size: u64) -> [Vec<u64>; 2] {
        let doc = Document::new(Arc::new(Memory(bytes)));
        let stop = AtomicBool::new(false);
        [false, true].map(|backward| {
            let mut from = if backward { u64::MAX } else { 0 };
            let mut out = Vec::new();
            while let Some(hit) = finder
                .find_in_parts(doc.content(), from, backward, &stop, size)
                .unwrap()
            {
                out.push(hit.start);
                from = if backward { hit.start } else { hit.start + 1 };
            }
            out
        })
    }

    fn reading(encoding: Encoding) -> Reading {
        Reading { encoding, start: 0 }
    }

    #[test]
    fn finds_both_ways_and_across_parts() {
        for size in [1, 3, 7, PART] {
            let find = |text, case| {
                let finder = Finder::text(text, case, reading(Encoding::Utf8)).unwrap();
                all(&finder, "Größe GRÖSSE größe".into(), size)
            };
            assert_eq!(find("größe", false), [vec![0, 16], vec![16, 0]]);
            assert_eq!(find("größe", true), [vec![16], vec![16]]);
            assert_eq!(find("none", false), [vec![], vec![]]);
        }
    }

    #[test]
    fn all_matches_are_found_once() {
        let doc = Document::new(Arc::new(Memory(b"aaaaa bAAb".into())));
        let finder = Finder::text("aa", false, reading(Encoding::Utf8)).unwrap();
        let go = AtomicBool::new(false);
        for size in [1, 2, 3, PART] {
            let found = finder.find_all_in_parts(doc.content(), &go, size).unwrap();
            assert_eq!(found.unwrap(), [0..2, 2..4, 7..9]);
        }
        assert!(finder.is_match(doc.content(), &(3..5)));
        assert!(
            !finder.is_match(doc.content(), &(3..6)) && !finder.is_match(doc.content(), &(4..6))
        );
        let stopped = finder.find_all(doc.content(), &AtomicBool::new(true));
        assert_eq!(stopped.unwrap(), None);
    }

    #[test]
    fn half_a_character_is_no_match() {
        // The second byte of the first one is a backslash.
        let text = encode(Encoding::ShiftJis, "ソ\\ソ").unwrap();
        assert_eq!(text[1], b'\\');
        let finder = Finder::text("\\", false, reading(Encoding::ShiftJis)).unwrap();
        assert_eq!(all(&finder, text, 2), [vec![2], vec![2]]);
        let text = encode(Encoding::Utf16Be, "\u{4100}a\u{61}b").unwrap();
        let finder = Finder::text("ab", false, reading(Encoding::Utf16Be)).unwrap();
        assert_eq!(all(&finder, text, 3), [vec![4], vec![4]]);
        let error = Finder::text("a日", false, reading(Encoding::Windows1252));
        assert!(error.unwrap_err().contains("日"));
    }

    #[test]
    fn bytes_are_found_wherever_they_are() {
        let find = |text| {
            all(
                &Finder::bytes(text).unwrap(),
                b"\0\x48\x8B\x01\x48\x9B".into(),
                2,
            )
        };
        assert_eq!(find("48 8b"), [vec![1], vec![1]]);
        assert_eq!(find("48?B"), [vec![1, 4], vec![4, 1]]);
        assert!(Finder::bytes("4").is_err() && Finder::bytes("xy").is_err());
        assert!(Finder::bytes("").is_err() && Finder::bytes("??").is_err());
    }

    #[test]
    fn a_search_stops_when_it_is_told() {
        let doc = Document::new(Arc::new(Memory(b"abc".into())));
        let finder = Finder::text("c", false, reading(Encoding::Utf8)).unwrap();
        let stopped = finder.find(doc.content(), 0, false, &AtomicBool::new(true));
        assert_eq!(stopped.unwrap(), None);
    }
}
