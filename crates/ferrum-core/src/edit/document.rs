//! A file with the changes made to it. The file itself stays as it is; the
//! changes are pieces in a tree, and every step can be undone.

use std::fmt;
use std::io;
use std::ops::Range;
use std::sync::{Arc, PoisonError, RwLock};

use super::bytes::{BLOCK, Bytes, Cached, IN_MEMORY, Source};
use super::encoding::Encoding;
use super::pieces::{ADDED, Piece, Pieces};

/// Replacing many places writes what is around them anew up to this length.
/// Otherwise every place becomes a piece, of which there can be so many.
const MOST_REWRITTEN: u64 = 256 * 1024 * 1024;
pub const MOST_PIECES: usize = 1_000_000;

/// Where the content became another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub at: u64,
    pub removed: u64,
    pub inserted: u64,
}

/// Steps of one kind that follow each other are undone together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Typed,
    Erased,
    /// Always a step of its own.
    Alone,
}

/// The caret, and where the selection started.
pub type Marks = (u64, u64);

/// How the content is read as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    pub encoding: Encoding,
    /// After the byte-order mark.
    pub start: u64,
}

/// One revision. It stays as it is and can be read by any thread.
#[derive(Clone)]
pub struct Content {
    pieces: Pieces,
    file: Arc<Cached>,
    /// All that was typed or pasted. Nothing is ever taken out, so undo
    /// finds it again.
    added: Arc<RwLock<Vec<u8>>>,
}

impl fmt::Debug for Content {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Content")
            .field("len", &self.pieces.len())
            .finish_non_exhaustive()
    }
}

impl Content {
    fn new(source: Arc<dyn Source>) -> Self {
        Self {
            pieces: Pieces::whole(source.len()),
            file: Arc::new(Cached::new(source)),
            added: Arc::default(),
        }
    }

    fn typed(&self, start: u64, count: usize, out: &mut Vec<u8>) {
        let added = self.added.read().unwrap_or_else(PoisonError::into_inner);
        let start = (start - ADDED) as usize;
        out.extend_from_slice(&added[start..start + count]);
    }

    /// The stretch around an offset that is read, or fails, as one.
    fn stretch(&self, at: u64) -> Range<u64> {
        let Some((piece, start)) = self.pieces.piece_at(at) else {
            return at..at;
        };
        let stored = piece.start + (at - start);
        let from = stored - stored % BLOCK;
        let left = stored - from.max(piece.start);
        let right = (from + BLOCK).min(piece.start + piece.len) - stored;
        at - left..at + right
    }
}

/// Goes through the cache.
impl Bytes for Content {
    fn len(&self) -> u64 {
        self.pieces.len()
    }

    fn read(&self, start: u64, count: usize) -> Result<Vec<u8>, String> {
        let end = start.saturating_add(count as u64).min(self.pieces.len());
        let mut out = Vec::with_capacity(end.saturating_sub(start) as usize);
        for part in self.pieces.parts(start..end) {
            if part.start >= ADDED {
                self.typed(part.start, part.len as usize, &mut out);
            } else {
                self.file.read(part.start, part.len as usize, &mut out)?;
            }
        }
        Ok(out)
    }

    fn edge_after(&self, at: u64) -> u64 {
        self.stretch(at).end
    }

    fn edge_before(&self, at: u64) -> u64 {
        self.stretch(at).start
    }
}

/// Goes past the cache, for threads that read a lot.
impl Source for Content {
    fn len(&self) -> u64 {
        self.pieces.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let end = offset
            .saturating_add(buf.len() as u64)
            .min(self.pieces.len());
        let mut done = 0;
        for part in self.pieces.parts(offset..end) {
            let to = &mut buf[done..done + part.len as usize];
            if part.start >= ADDED {
                let mut typed = Vec::new();
                self.typed(part.start, to.len(), &mut typed);
                to.copy_from_slice(&typed);
            } else if self.file.source.read_at(part.start, to)? < to.len() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            done += part.len as usize;
        }
        Ok(done)
    }
}

struct Step {
    at: u64,
    removed: Vec<Piece>,
    inserted: Vec<Piece>,
    kind: Kind,
    marks: (Marks, Marks),
    /// Before and after a conversion.
    readings: Option<(Reading, Reading)>,
}

fn length(pieces: &[Piece]) -> u64 {
    pieces.iter().map(|piece| piece.len).sum()
}

fn append(all: &mut Vec<Piece>, more: &[Piece]) {
    for &piece in more {
        match all.last_mut() {
            Some(last) if last.start + last.len == piece.start => last.len += piece.len,
            _ => all.push(piece),
        }
    }
}

impl Step {
    /// Takes in a step that goes on where this one stopped.
    fn join(&mut self, next: &Step) -> bool {
        let gone = length(&next.removed);
        let end = self.at + length(&self.inserted);
        if next.kind == Kind::Erased && next.at + gone == self.at {
            // Backspace.
            let mut removed = next.removed.clone();
            append(&mut removed, &self.removed);
            (self.at, self.removed) = (next.at, removed);
        } else if next.at == end {
            append(&mut self.removed, &next.removed);
            append(&mut self.inserted, &next.inserted);
        } else if next.at + gone == end && next.at >= self.at {
            // The second digit of a byte takes the place of the first.
            let mut left = next.at - self.at;
            self.inserted.retain_mut(|piece| {
                piece.len = piece.len.min(left);
                left -= piece.len;
                piece.len > 0
            });
            append(&mut self.inserted, &next.inserted);
        } else {
            return false;
        }
        self.marks.1 = next.marks.1;
        true
    }
}

pub struct Document {
    content: Content,
    steps: Vec<Step>,
    /// How many of them are done and not undone.
    at: usize,
    /// How many were done in what is on the disk; `None` when that cannot be
    /// reached any more.
    saved: Option<usize>,
    /// The last step can still grow.
    open: bool,
    /// Nobody else can change the file.
    secured: bool,
}

impl fmt::Debug for Document {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Document")
            .field("content", &self.content)
            .field("steps", &(self.at, self.steps.len()))
            .finish_non_exhaustive()
    }
}

/// What undoing or redoing did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Done {
    pub change: Change,
    pub marks: Marks,
    pub reading: Option<Reading>,
}

impl Document {
    pub fn new(source: Arc<dyn Source>) -> Self {
        Self {
            content: Content::new(source),
            steps: Vec::new(),
            at: 0,
            saved: Some(0),
            open: false,
            secured: false,
        }
    }

    pub fn content(&self) -> &Content {
        &self.content
    }

    /// Whether it differs from what is on the disk.
    pub fn dirty(&self) -> bool {
        self.saved != Some(self.at)
    }

    /// Whether the pieces are read from the file itself, not from memory.
    pub fn keeps_file(&self) -> bool {
        !self.content.file.source.held()
    }

    /// This revision is on the disk now.
    pub fn set_saved(&mut self) {
        self.saved = Some(self.at);
        self.open = false;
    }

    /// The next edit is a step of its own.
    pub fn close_step(&mut self) {
        self.open = false;
    }

    pub fn can_undo(&self) -> bool {
        self.at > 0
    }

    pub fn can_redo(&self) -> bool {
        self.at < self.steps.len()
    }

    /// Before the first edit: the pieces need the file as it is.
    fn secure(&mut self) -> io::Result<()> {
        if !self.secured {
            if let Some(source) = self.content.file.source.secure()? {
                self.content.file = Arc::new(Cached::new(source));
            }
            self.secured = true;
        }
        Ok(())
    }

    /// Puts bytes in the place of a range, which has to be inside.
    pub fn replace(
        &mut self,
        range: Range<u64>,
        bytes: &[u8],
        kind: Kind,
        marks: (Marks, Marks),
        readings: Option<(Reading, Reading)>,
    ) -> io::Result<Change> {
        self.secure()?;
        let inserted = Vec::from_iter(self.store(bytes));
        Ok(self.exchange(range, inserted, kind, marks, readings))
    }

    /// Keeps new bytes. `None` when there are none.
    fn store(&self, bytes: &[u8]) -> Option<Piece> {
        let added = self.content.added.write();
        let mut added = added.unwrap_or_else(PoisonError::into_inner);
        let start = ADDED + added.len() as u64;
        added.extend_from_slice(bytes);
        let len = bytes.len() as u64;
        (len > 0).then_some(Piece { start, len })
    }

    /// Puts the same bytes in the place of many ranges, as one step. They
    /// are inside, in their order, and do not overlap.
    pub fn replace_all(
        &mut self,
        ranges: &[Range<u64>],
        bytes: &[u8],
        marks: (Marks, Marks),
    ) -> io::Result<Option<Change>> {
        let (Some(first), Some(last)) = (ranges.first(), ranges.last()) else {
            return Ok(None);
        };
        self.secure()?;
        let span = first.start..last.end;
        let gone: u64 = ranges.iter().map(|range| range.end - range.start).sum();
        let new = (ranges.len() as u64).saturating_mul(bytes.len() as u64);
        let len = (span.end - span.start - gone).saturating_add(new);
        let inserted = if span.end - span.start <= IN_MEMORY && len <= MOST_REWRITTEN {
            let old = Bytes::read(&self.content, span.start, (span.end - span.start) as usize)
                .map_err(io::Error::other)?;
            let mut all = Vec::with_capacity(len as usize);
            let mut at = 0;
            for range in ranges {
                all.extend_from_slice(&old[at..(range.start - span.start) as usize]);
                all.extend_from_slice(bytes);
                at = (range.end - span.start) as usize;
            }
            Vec::from_iter(self.store(&all))
        } else if ranges.len() <= MOST_PIECES {
            let new = self.store(bytes);
            let mut inserted = Vec::with_capacity(2 * ranges.len());
            let mut at = span.start;
            for range in ranges {
                inserted.extend(self.content.pieces.parts(at..range.start));
                inserted.extend(new);
                at = range.end;
            }
            inserted
        } else {
            return Err(io::Error::other(
                "these are too many places to replace at once",
            ));
        };
        let change = self.exchange(span, inserted, Kind::Alone, marks, None);
        Ok(Some(change))
    }

    fn exchange(
        &mut self,
        range: Range<u64>,
        inserted: Vec<Piece>,
        kind: Kind,
        marks: (Marks, Marks),
        readings: Option<(Reading, Reading)>,
    ) -> Change {
        let len = length(&inserted);
        let step = Step {
            at: range.start,
            removed: self.content.pieces.parts(range.clone()),
            inserted,
            kind,
            marks,
            readings,
        };
        self.content.pieces = self.content.pieces.replace(range.clone(), &step.inserted);
        self.steps.truncate(self.at);
        if self.saved.is_some_and(|saved| saved > self.at) {
            self.saved = None;
        }
        let joined = self.open
            && kind != Kind::Alone
            && self
                .steps
                .last_mut()
                .is_some_and(|last| last.kind == kind && last.join(&step));
        if !joined {
            self.steps.push(step);
            self.at += 1;
        }
        self.open = true;
        Change {
            at: range.start,
            removed: range.end - range.start,
            inserted: len,
        }
    }

    fn swap(&mut self, at: u64, old: &[Piece], new: &[Piece]) -> Change {
        let (removed, inserted) = (length(old), length(new));
        self.content.pieces = self.content.pieces.replace(at..at + removed, new);
        self.open = false;
        Change {
            at,
            removed,
            inserted,
        }
    }

    pub fn undo(&mut self) -> Option<Done> {
        let index = self.at.checked_sub(1)?;
        let step = self.steps.get(index)?;
        let (at, old, new) = (step.at, step.inserted.clone(), step.removed.clone());
        let (marks, reading) = (step.marks.0, step.readings.map(|both| both.0));
        self.at = index;
        Some(Done {
            change: self.swap(at, &old, &new),
            marks,
            reading,
        })
    }

    pub fn redo(&mut self) -> Option<Done> {
        let step = self.steps.get(self.at)?;
        let (at, old, new) = (step.at, step.removed.clone(), step.inserted.clone());
        let (marks, reading) = (step.marks.1, step.readings.map(|both| both.1));
        self.at += 1;
        Some(Done {
            change: self.swap(at, &old, &new),
            marks,
            reading,
        })
    }
}
