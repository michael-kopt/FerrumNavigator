//! What an editor window shows and does: the document, the view, the caret
//! and the selection. Everything here is quick, however large the file is;
//! searching and saving are done by other threads with [`Editor::content`].

use std::io;
use std::ops::Range;
use std::sync::Arc;

use super::bytes::{Bytes, IN_MEMORY, Source};
use super::document::{Change, Content, Document, Done, Kind, Reading};
use super::encoding::{self, Encoding};
use super::hex;
use super::lines::{LineIndex, Wake};
use super::rows::{Layout, ROW, Row, width};

/// Bytes looked at to guess the encoding.
const SAMPLE: usize = 64 * 1024;
/// Characters that a jump over a word passes at most.
const WORD: usize = 4096;
/// Most that is copied, and most as digits.
const COPIED: u64 = 64 * 1024 * 1024;
const COPIED_DIGITS: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Text,
    Hex,
}

/// The two sides of the hex view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Digits,
    Characters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    /// The ends of the row.
    Home,
    End,
    /// The ends of the file.
    First,
    Last,
    WordLeft,
    WordRight,
}

/// A visible row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub text: String,
    /// What is selected, in columns.
    pub marks: Vec<Range<usize>>,
}

pub struct Editor {
    doc: Document,
    reading: Reading,
    view: View,
    wrap: bool,
    /// The size of the window in characters.
    size: (usize, usize),
    /// Where the first visible row starts.
    top: u64,
    /// Columns that are scrolled past.
    left: usize,
    caret: u64,
    /// The other end of the selection.
    anchor: u64,
    /// The column that going up and down keeps to.
    goal: Option<usize>,
    /// What is typed goes between characters and not over them.
    insert: [bool; 2],
    region: Region,
    /// The first digit of the byte at the caret was typed.
    half: bool,
    line_break: &'static str,
    lines: Option<LineIndex>,
    wake: Option<Wake>,
}

impl std::fmt::Debug for Editor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Editor")
            .field("doc", &self.doc)
            .finish_non_exhaustive()
    }
}

/// After the byte-order mark, if there is one.
fn start_of(content: &Content, encoding: Encoding) -> u64 {
    let bom = encoding.bom();
    let marked = !bom.is_empty() && content.read(0, bom.len()).is_ok_and(|head| head == bom);
    if marked { bom.len() as u64 } else { 0 }
}

impl Editor {
    /// `wake` is called by any thread when a line number is known that was
    /// asked for. Without it the lines are not counted.
    pub fn new(source: Arc<dyn Source>, wake: Option<Wake>) -> io::Result<Self> {
        let doc = Document::new(source);
        let sample = Bytes::read(doc.content(), 0, SAMPLE).map_err(io::Error::other)?;
        let guess = encoding::detect(&sample);
        let encoding = guess.encoding;
        let start = start_of(doc.content(), encoding);
        let mut editor = Self {
            doc,
            reading: Reading { encoding, start },
            view: if guess.binary { View::Hex } else { View::Text },
            wrap: false,
            size: (80, 25),
            top: 0,
            left: 0,
            caret: 0,
            anchor: 0,
            goal: None,
            insert: [true, false],
            region: Region::Digits,
            half: false,
            line_break: encoding::line_break(encoding, &sample),
            lines: None,
            wake,
        };
        if editor.view == View::Text {
            (editor.top, editor.caret, editor.anchor) = (start, start, start);
        }
        editor.count_lines();
        Ok(editor)
    }

    /// The same view and place as another one, for a file read again.
    pub fn like(mut self, other: &Editor) -> Self {
        (self.wrap, self.size) = (other.wrap, other.size);
        (self.insert, self.region) = (other.insert, other.region);
        if self.reading.encoding != other.reading.encoding {
            self.set_encoding(other.reading.encoding);
        }
        (self.top, self.caret) = (other.top, other.caret);
        self.view = other.view;
        self.settle();
        self.anchor = self.caret;
        self
    }

    fn count_lines(&mut self) {
        self.lines = self.wake.clone().and_then(|wake| {
            let content = Arc::new(self.doc.content().clone());
            LineIndex::start(content, self.reading.encoding, wake).ok()
        });
    }

    /// This revision, for other threads.
    pub fn content(&self) -> &Content {
        self.doc.content()
    }

    pub fn len(&self) -> u64 {
        Bytes::len(self.doc.content())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dirty(&self) -> bool {
        self.doc.dirty()
    }

    /// Whether nothing can be undone any more once this is saved.
    pub fn forgets(&self) -> bool {
        self.doc.keeps_file() && self.doc.can_undo()
    }

    pub fn can_undo(&self) -> bool {
        self.doc.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.doc.can_redo()
    }

    pub fn view(&self) -> View {
        self.view
    }

    pub fn region(&self) -> Region {
        self.region
    }

    pub fn wrap(&self) -> bool {
        self.wrap
    }

    pub fn left(&self) -> usize {
        self.left
    }

    pub fn reading(&self) -> Reading {
        self.reading
    }

    /// Whether there is a byte-order mark.
    pub fn marked(&self) -> bool {
        self.reading.start > 0
    }

    pub fn inserts(&self) -> bool {
        self.insert[self.view as usize]
    }

    pub fn toggle_insert(&mut self) {
        let mode = &mut self.insert[self.view as usize];
        *mode = !*mode;
    }

    pub fn selection(&self) -> Range<u64> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    fn layout(&self) -> Layout {
        Layout {
            wrap: self.wrap.then_some(self.size.0),
            ..Layout::plain(self.reading.encoding, self.reading.start)
        }
    }

    fn row(&self, start: u64) -> Row {
        self.layout().row(self.doc.content(), start)
    }

    /// The start of the row that has this offset.
    fn row_at(&self, pos: u64) -> u64 {
        match self.view {
            View::Text => self.layout().row_at(self.doc.content(), pos),
            View::Hex => pos.min(self.len()) / hex::ROW * hex::ROW,
        }
    }

    fn next_row(&self, row: u64) -> Option<u64> {
        match self.view {
            View::Text => self.layout().next_row(self.doc.content(), row),
            View::Hex => Some(row + hex::ROW).filter(|&next| next <= self.len()),
        }
    }

    fn back(&self, row: u64, count: usize) -> u64 {
        match self.view {
            View::Text => self.layout().back(self.doc.content(), row, count as u64),
            View::Hex => row.saturating_sub(count as u64 * hex::ROW),
        }
    }

    /// Puts the caret and the top row where such can be, after a change.
    fn settle(&mut self) {
        let len = self.len();
        (self.caret, self.anchor) = (self.caret.min(len), self.anchor.min(len));
        if self.view == View::Text {
            let layout = self.layout();
            let content = self.doc.content();
            let place = |at: u64| layout.character(content, at.max(layout.start));
            (self.caret, self.anchor) = (place(self.caret), place(self.anchor));
        }
        self.top = self.row_at(self.top);
        (self.half, self.goal) = (false, None);
    }

    pub fn set_size(&mut self, columns: usize, rows: usize) {
        let size = (columns.max(8), rows.max(1));
        if size != self.size {
            self.size = size;
            self.top = self.row_at(self.top);
        }
    }

    pub fn set_wrap(&mut self, wrap: bool) {
        (self.wrap, self.left) = (wrap, 0);
        self.settle();
        self.reveal();
    }

    pub fn set_view(&mut self, view: View) {
        if view != self.view {
            (self.view, self.left) = (view, 0);
            self.doc.close_step();
            self.settle();
            self.reveal();
        }
    }

    pub fn set_region(&mut self, region: Region) {
        (self.region, self.half) = (region, false);
    }

    /// Reads the same bytes in another way.
    pub fn set_encoding(&mut self, encoding: Encoding) {
        self.reading = Reading {
            encoding,
            start: start_of(self.doc.content(), encoding),
        };
        let sample = Bytes::read(self.doc.content(), 0, SAMPLE).unwrap_or_default();
        self.line_break = encoding::line_break(encoding, &sample);
        self.count_lines();
        self.doc.close_step();
        self.settle();
        self.reveal();
    }

    // The rows that are seen.

    /// Up to `count` rows, and where the caret is: row and column.
    pub fn rows(&self, count: usize) -> (Vec<Shown>, Option<(usize, usize)>) {
        let mut rows = Vec::with_capacity(count);
        let mut caret = None;
        let mut next = Some(self.top);
        while let Some(start) = next.filter(|_| rows.len() < count) {
            let (shown, column) = match self.view {
                View::Text => self.text_row(start),
                View::Hex => self.hex_row(start),
            };
            if let Some(column) = column {
                caret = Some((rows.len(), column));
            }
            rows.push(shown);
            next = self.next_row(start);
        }
        (rows, caret)
    }

    fn text_row(&self, start: u64) -> (Shown, Option<usize>) {
        let row = self.row(start);
        let selected = self.selection();
        let cells = row.span(&selected);
        let mut mark = row.column(cells.start)..row.column(cells.end);
        // The line break shows as a space.
        if row.broke && selected.start <= row.end && selected.end > row.end {
            let end = row.column(row.cells.len());
            mark = if mark.is_empty() { end } else { mark.start }..end + 1;
        }
        let caret = row
            .has(self.caret, self.len())
            .then(|| row.column(row.cell(self.caret)));
        let shown = Shown {
            text: row.text,
            marks: Vec::from_iter((!mark.is_empty()).then_some(mark)),
        };
        (shown, caret)
    }

    /// Where the digits and the characters start.
    fn hex_columns(&self) -> (usize, usize) {
        let digits = hex::offset_digits(self.len()) + 2;
        (digits, digits + hex::WIDTH + 2)
    }

    fn hex_row(&self, start: u64) -> (Shown, Option<usize>) {
        let (digits, characters) = self.hex_columns();
        let mut text = format!("{start:0width$X}  ", width = digits - 2);
        match Bytes::read(self.doc.content(), start, hex::ROW as usize) {
            Ok(bytes) => {
                for (i, byte) in bytes.iter().enumerate() {
                    while text.len() < digits + hex::column(i) {
                        text.push(' ');
                    }
                    text.push_str(&format!("{byte:02X}"));
                }
                while text.len() < characters {
                    text.push(' ');
                }
                text.extend(bytes.iter().map(|&byte| hex::character(byte)));
            }
            Err(reason) => text.push_str(&format!("[These bytes cannot be read: {reason}]")),
        }
        let place = |at: u64| at.clamp(start, start + hex::ROW) - start;
        let selected = self.selection();
        let (from, to) = (place(selected.start) as usize, place(selected.end) as usize);
        let marks = if from < to {
            vec![
                digits + hex::column(from)..digits + hex::column(to - 1) + 2,
                characters + from..characters + to,
            ]
        } else {
            Vec::new()
        };
        let here = (start..start + hex::ROW).contains(&self.caret);
        let caret = here.then(|| self.hex_caret());
        (Shown { text, marks }, caret)
    }

    fn hex_caret(&self) -> usize {
        let (digits, characters) = self.hex_columns();
        let index = (self.caret % hex::ROW) as usize;
        match self.region {
            Region::Digits => digits + hex::column(index) + usize::from(self.half),
            Region::Characters => characters + index,
        }
    }

    // Scrolling.

    /// Columns that can be scrolled to; 0 when all fit.
    pub fn scroll_width(&self) -> usize {
        match self.view {
            View::Text if self.wrap => 0,
            View::Text => ROW,
            View::Hex => self.hex_columns().1 + hex::ROW as usize + 1,
        }
    }

    pub fn scroll_columns(&mut self, to: usize) {
        self.left = to.min(self.scroll_width().saturating_sub(self.size.0));
    }

    /// The highest top row that still fills the window.
    fn last_top(&self) -> u64 {
        self.back(self.row_at(self.len()), self.size.1 - 1)
    }

    pub fn scroll(&mut self, rows: isize) {
        if rows < 0 {
            self.top = self.back(self.top, rows.unsigned_abs());
            return;
        }
        let last = self.last_top();
        for _ in 0..rows {
            match self.next_row(self.top).filter(|&next| next <= last) {
                Some(next) => self.top = next,
                None => break,
            }
        }
    }

    /// To a share of the file, as when the scroll bar is dragged.
    pub fn scroll_to(&mut self, share: f64) {
        let pos = (self.len() as f64 * share.clamp(0.0, 1.0)) as u64;
        self.top = self.row_at(pos).min(self.last_top());
    }

    /// The shares of the file at the top and at the end of the window.
    pub fn shares(&self) -> (f64, f64) {
        let mut end = self.top;
        for _ in 0..self.size.1 {
            match self.next_row(end) {
                Some(next) => end = next,
                None => {
                    end = self.len();
                    break;
                }
            }
        }
        let len = self.len().max(1) as f64;
        let first = self.top <= self.reading.start;
        (
            if first { 0.0 } else { self.top as f64 / len },
            if self.is_empty() {
                1.0
            } else {
                end as f64 / len
            },
        )
    }

    /// Scrolls as little as it takes to show the caret.
    fn reveal(&mut self) {
        let row = self.row_at(self.caret);
        let highest = self.back(row, self.size.1 - 1);
        self.top = self.top.clamp(highest, row);
        let column = match self.view {
            View::Text if self.wrap => return,
            View::Text => {
                let row = self.row(row);
                row.column(row.cell(self.caret))
            }
            View::Hex => self.hex_caret(),
        };
        // A little is seen on the other side, too.
        let near = 4.min(self.size.0 / 4);
        if column < self.left + near {
            self.left = column.saturating_sub(near);
        } else if column + near >= self.left + self.size.0 {
            self.left = column + near + 1 - self.size.0;
        }
    }

    // The caret.

    /// Puts the caret somewhere. With `select` the other end stays.
    fn go(&mut self, to: u64, select: bool) {
        self.caret = to;
        if !select {
            self.anchor = to;
        }
        self.half = false;
        self.doc.close_step();
        self.reveal();
    }

    pub fn step(&mut self, step: Move, select: bool) {
        let selected = self.selection();
        let alone = select || selected.is_empty();
        let to = match step {
            Move::Left if !alone => selected.start,
            Move::Right if !alone => selected.end,
            Move::Left => self.before(self.caret),
            Move::Right => self.after(self.caret),
            Move::Home => match self.view {
                View::Text => self.row_at(self.caret),
                View::Hex => self.caret / hex::ROW * hex::ROW,
            },
            Move::End => match self.view {
                View::Text => {
                    let row = self.row(self.row_at(self.caret));
                    row.offset(row.cells.len(), self.len())
                }
                View::Hex => (self.caret / hex::ROW * hex::ROW + hex::ROW - 1).min(self.len()),
            },
            Move::First => self.first(),
            Move::Last => self.len(),
            Move::WordLeft => self.word_left(),
            Move::WordRight => self.word_right(),
            Move::Up => return self.go_rows(-1, select),
            Move::Down => return self.go_rows(1, select),
            Move::PageUp | Move::PageDown => {
                let page = (self.size.1 as isize - 1).max(1);
                let rows = if step == Move::PageUp { -page } else { page };
                self.scroll(rows);
                return self.go_rows(rows, select);
            }
        };
        self.goal = None;
        self.go(to, select);
    }

    fn first(&self) -> u64 {
        match self.view {
            View::Text => self.reading.start,
            View::Hex => 0,
        }
    }

    fn before(&self, at: u64) -> u64 {
        match self.view {
            View::Text => self.layout().before(self.doc.content(), at),
            View::Hex => at.saturating_sub(1),
        }
    }

    fn after(&self, at: u64) -> u64 {
        match self.view {
            View::Text => self.layout().after(self.doc.content(), at),
            View::Hex => (at + 1).min(self.len()),
        }
    }

    fn go_rows(&mut self, rows: isize, select: bool) {
        if self.view == View::Hex {
            let by = rows.unsigned_abs() as u64 * hex::ROW;
            let index = self.caret % hex::ROW;
            let to = if rows < 0 {
                self.caret.checked_sub(by).unwrap_or(index)
            } else {
                (self.caret + by).min(self.len())
            };
            return self.go(to, select);
        }
        let mut at = self.row_at(self.caret);
        let row = self.row(at);
        let goal = self
            .goal
            .unwrap_or_else(|| row.column(row.cell(self.caret)));
        if rows < 0 {
            at = self.back(at, rows.unsigned_abs());
        } else {
            for _ in 0..rows {
                match self.next_row(at) {
                    Some(next) => at = next,
                    None => break,
                }
            }
        }
        let row = self.row(at);
        self.go(row.offset(row.cell_at(goal), self.len()), select);
        self.goal = Some(goal);
    }

    fn character(&self, at: u64) -> Option<char> {
        let bytes = Bytes::read(self.doc.content(), at, 8).ok()?;
        encoding::decode(self.reading.encoding, &bytes, 0, true).map(|(c, _)| c)
    }

    /// Letters, spaces and all others stay together.
    fn class(&self, at: u64) -> Option<u8> {
        self.character(at).map(|c| match c {
            c if c.is_alphanumeric() || c == '_' => 0,
            '\r' | '\n' => 3,
            c if c.is_whitespace() => 1,
            _ => 2,
        })
    }

    fn word_right(&self) -> u64 {
        if self.view == View::Hex {
            return (self.caret + 8).min(self.len());
        }
        let mut at = self.caret;
        let first = self.class(at);
        let mut spaces = first == Some(1);
        for _ in 0..WORD {
            at = self.after(at);
            let class = self.class(at);
            spaces |= class == Some(1);
            let more = class.is_some()
                && first != Some(3)
                && (class == Some(1) || class == first && !spaces);
            if !more {
                break;
            }
        }
        at
    }

    fn word_left(&self) -> u64 {
        if self.view == View::Hex {
            return self.caret.saturating_sub(8);
        }
        let mut at = self.before(self.caret);
        for _ in 0..WORD {
            if self.class(at) != Some(1) || at <= self.reading.start {
                break;
            }
            at = self.before(at);
        }
        let class = self.class(at);
        for _ in 0..WORD {
            let next = self.before(at);
            if next == at || class == Some(3) || self.class(next) != class {
                break;
            }
            at = next;
        }
        at
    }

    /// The offset at a row and column of the window; rows outside count too.
    fn place(&self, row: isize, column: usize) -> (u64, Region) {
        let mut at = self.top;
        if row < 0 {
            at = self.back(at, row.unsigned_abs());
        }
        for _ in 0..row {
            match self.next_row(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        if self.view == View::Text {
            let row = self.row(at);
            return (row.offset(row.cell_at(column), self.len()), self.region);
        }
        let (digits, characters) = self.hex_columns();
        let (index, region) = if column + 1 < characters {
            let index = hex::index(column.saturating_sub(digits));
            (index, Region::Digits)
        } else {
            let index = (column + 1 - characters).saturating_sub(1);
            (index.min(hex::ROW as usize - 1), Region::Characters)
        };
        ((at + index as u64).min(self.len()), region)
    }

    /// The mouse: a click, or with `select` a drag or Shift.
    pub fn point(&mut self, row: isize, column: usize, select: bool) {
        let (at, region) = self.place(row, column);
        if !select {
            self.region = region;
        }
        self.goal = None;
        self.go(at, select);
    }

    /// A double click.
    pub fn select_word(&mut self) {
        if self.view == View::Hex || self.class(self.caret).is_none_or(|class| class == 3) {
            return;
        }
        let class = self.class(self.caret);
        let (mut start, mut end) = (self.caret, self.after(self.caret));
        for _ in 0..WORD {
            let before = self.before(start);
            if before == start || self.class(before) != class {
                break;
            }
            start = before;
        }
        for _ in 0..WORD {
            if self.class(end) != class {
                break;
            }
            end = self.after(end);
        }
        self.select(start..end);
    }

    pub fn select_all(&mut self) {
        // The window stays where it is.
        (self.anchor, self.caret) = (self.first(), self.len());
        (self.half, self.goal) = (false, None);
        self.doc.close_step();
    }

    /// Selects a range and shows it: a match.
    pub fn select(&mut self, range: Range<u64>) {
        self.goal = None;
        self.go(range.start, false);
        self.go(range.end, true);
    }

    /// Line and column of the caret, from 1. Each is `None` while it is not
    /// known, or because the line is too long to look for its start.
    pub fn position(&self) -> (Option<u64>, Option<usize>) {
        let line = self
            .lines
            .as_ref()
            .and_then(|lines| lines.line_at(self.caret));
        let content = self.doc.content();
        let (start, known) = self.layout().line_start(content, self.caret);
        let column = known
            .then(|| Bytes::read(content, start, self.caret.saturating_sub(start) as usize))
            .and_then(Result::ok);
        let encoding = self.reading.encoding;
        (
            line,
            column.map(|bytes| encoding::text(encoding, &bytes).chars().count() + 1),
        )
    }

    /// Where a search starts that goes on from what is seen: at the last
    /// match, or at the top.
    pub fn seen(&self, backward: bool) -> u64 {
        let selected = self.selection();
        match () {
            _ if selected.is_empty() => self.top,
            _ if backward => selected.start,
            _ => selected.end,
        }
    }

    pub fn caret(&self) -> u64 {
        self.caret
    }

    // Changes.

    fn edit(&mut self, range: Range<u64>, bytes: &[u8], kind: Kind) -> Result<(), String> {
        let before = (self.caret, self.anchor);
        let to = range.start + bytes.len() as u64;
        let change = self
            .doc
            .replace(range, bytes, kind, (before, (to, to)), None)
            .map_err(|error| format!("The file cannot be changed: {error}"))?;
        (self.caret, self.anchor) = (to, to);
        self.changed(change);
        Ok(())
    }

    fn changed(&mut self, change: Change) {
        self.reading.start = start_of(self.doc.content(), self.reading.encoding);
        if let Some(lines) = &self.lines {
            lines.edit(Arc::new(self.doc.content().clone()), change);
        }
        self.settle();
        self.reveal();
    }

    fn encode(&self, text: &str) -> Result<Vec<u8>, String> {
        let encoding = self.reading.encoding;
        encoding::encode(encoding, text).map_err(|c| {
            format!(
                "{} has no character “{c}”. Convert the file to UTF-8 first: Encoding menu",
                encoding.label()
            )
        })
    }

    /// What was typed, a character or more.
    pub fn type_text(&mut self, text: &str) -> Result<(), String> {
        if self.view == View::Hex && self.region == Region::Digits {
            for c in text.chars() {
                if let Some(digit) = c.to_digit(16) {
                    self.type_digit(digit as u8)?;
                }
            }
            return Ok(());
        }
        let bytes = self.encode(text)?;
        let mut range = self.selection();
        if range.is_empty() && !self.inserts() {
            range.end = match self.view {
                View::Hex => (range.start + bytes.len() as u64).min(self.len()),
                // Not over the end of the line.
                View::Text if self.class(range.start).is_some_and(|class| class != 3) => {
                    self.after(range.start)
                }
                View::Text => range.start,
            };
        }
        let kind = if self.selection().is_empty() {
            Kind::Typed
        } else {
            Kind::Alone
        };
        self.edit(range, &bytes, kind)
    }

    fn type_digit(&mut self, digit: u8) -> Result<(), String> {
        let selected = self.selection();
        if !selected.is_empty() {
            if self.inserts() {
                self.edit(selected, &[], Kind::Alone)?;
            } else {
                self.go(selected.start, false);
            }
        }
        let at = self.caret;
        let old = Bytes::read(self.doc.content(), at, 1)?.first().copied();
        let second = self.half;
        let (range, byte) = match old {
            Some(old) if second => (at..at + 1, old & 0xF0 | digit),
            Some(old) if !self.inserts() => (at..at + 1, digit << 4 | old & 0x0F),
            _ => (at..at, digit << 4),
        };
        self.edit(range, &[byte], Kind::Typed)?;
        if !second {
            // The caret waits for the other digit.
            (self.caret, self.anchor, self.half) = (at, at, true);
            self.reveal();
        }
        Ok(())
    }

    /// Enter. Does nothing in the hex view.
    pub fn new_line(&mut self) -> Result<(), String> {
        if self.view == View::Hex {
            return Ok(());
        }
        let bytes = self.encode(self.line_break)?;
        self.edit(self.selection(), &bytes, Kind::Alone)
    }

    /// Deletes the selection, or what is before or after the caret.
    pub fn delete(&mut self, back: bool) -> Result<(), String> {
        let selected = self.selection();
        if !selected.is_empty() {
            return self.edit(selected, &[], Kind::Alone);
        }
        let at = self.caret;
        let range = if back {
            self.before(at)..at
        } else {
            at..self.after(at)
        };
        if range.is_empty() {
            return Ok(());
        }
        self.edit(range, &[], Kind::Erased)
    }

    /// The selection for the clipboard: as digits from their side of the hex
    /// view, else as text.
    pub fn copy(&self) -> Result<String, String> {
        let selected = self.selection();
        let count = selected.end - selected.start;
        let digits = self.view == View::Hex && self.region == Region::Digits;
        let most = if digits { COPIED_DIGITS } else { COPIED };
        if count > most {
            let most = most / 1024 / 1024;
            return Err(format!("At most {most} MB can be copied at once"));
        }
        let bytes = Bytes::read(self.doc.content(), selected.start, count as usize)?;
        Ok(if digits {
            hex::digits(&bytes)
        } else {
            // A zero would end the text there.
            encoding::text(self.reading.encoding, &bytes).replace('\0', " ")
        })
    }

    pub fn paste(&mut self, text: &str) -> Result<(), String> {
        let bytes = match (self.view, self.region) {
            (View::Hex, Region::Digits) => hex::exact(text)?,
            (View::Hex, Region::Characters) => self.encode(text)?,
            (View::Text, _) => {
                let plain = text.replace("\r\n", "\n").replace('\r', "\n");
                self.encode(&plain.replace('\n', self.line_break))?
            }
        };
        let mut range = self.selection();
        if range.is_empty() && self.view == View::Hex && !self.inserts() {
            range.end = (range.start + bytes.len() as u64).min(self.len());
        }
        if range.is_empty() && bytes.is_empty() {
            return Ok(());
        }
        self.edit(range, &bytes, Kind::Alone)
    }

    /// What is to take the place of something found: text, or bytes as
    /// digits.
    pub fn replacement(&self, text: &str, digits: bool) -> Result<Vec<u8>, String> {
        if digits {
            hex::exact(text)
        } else {
            self.encode(text)
        }
    }

    /// Puts bytes in the place of the selection.
    pub fn replace(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.edit(self.selection(), bytes, Kind::Alone)
    }

    /// Puts bytes in the place of all these ranges, as one step.
    pub fn replace_all(&mut self, ranges: &[Range<u64>], bytes: &[u8]) -> Result<(), String> {
        let before = (self.caret, self.anchor);
        // The caret stays with the text it is in.
        let mut caret = self.caret;
        for range in ranges.iter().take_while(|range| range.start < self.caret) {
            caret = if range.end <= self.caret {
                caret + bytes.len() as u64 - (range.end - range.start)
            } else {
                caret - (self.caret - range.start)
            };
        }
        let change = self
            .doc
            .replace_all(ranges, bytes, (before, (caret, caret)))
            .map_err(|error| format!("The file cannot be changed: {error}"))?;
        if let Some(change) = change {
            (self.caret, self.anchor) = (caret, caret);
            self.changed(change);
        }
        Ok(())
    }

    pub fn undo(&mut self) -> bool {
        let done = self.doc.undo();
        self.went(done)
    }

    pub fn redo(&mut self) -> bool {
        let done = self.doc.redo();
        self.went(done)
    }

    fn went(&mut self, done: Option<Done>) -> bool {
        let Some(done) = done else {
            return false;
        };
        (self.caret, self.anchor) = done.marks;
        match done.reading {
            Some(reading) => self.set_encoding(reading.encoding),
            None => self.changed(done.change),
        }
        true
    }

    /// Writes the text in another encoding, with or without a byte-order
    /// mark. The file changes when it is saved.
    pub fn convert(&mut self, to: Encoding, mark: bool) -> Result<(), String> {
        if self.len() > IN_MEMORY {
            let most = IN_MEMORY / 1024 / 1024;
            return Err(format!("Files over {most} MB cannot be converted"));
        }
        let from = self.reading;
        let bytes = Bytes::read(self.doc.content(), 0, self.len() as usize)?;
        let mut out = if mark { to.bom().to_vec() } else { Vec::new() };
        let mut at = from.start as usize;
        let mut caret = out.len() as u64;
        while let Some((c, n)) = encoding::decode(from.encoding, &bytes, at, true) {
            if at as u64 <= self.caret {
                caret = out.len() as u64;
            }
            if c == '\u{FFFD}' {
                return Err(format!(
                    "The byte at offset {at} is no {}. Choose the encoding that it is read with \
                     first",
                    from.encoding.label()
                ));
            }
            if !encoding::put(to, c, &mut out) {
                return Err(format!(
                    "{} has no character “{c}”, which is at offset {at}",
                    to.label()
                ));
            }
            at += n;
        }
        if self.caret >= bytes.len() as u64 {
            caret = out.len() as u64;
        }
        if out == bytes && to == from.encoding {
            return Ok(());
        }
        let after = Reading {
            encoding: to,
            start: if mark { to.bom().len() as u64 } else { 0 },
        };
        let marks = ((self.caret, self.anchor), (caret, caret));
        self.doc
            .replace(
                0..bytes.len() as u64,
                &out,
                Kind::Alone,
                marks,
                Some((from, after)),
            )
            .map_err(|error| format!("The file cannot be changed: {error}"))?;
        (self.caret, self.anchor) = (caret, caret);
        self.set_encoding(to);
        Ok(())
    }

    /// The file has this content now. `source` reads it from there: a large
    /// one goes on with that, and can no longer undo what was before.
    pub fn saved(&mut self, source: Option<Arc<dyn Source>>) {
        if let Some(source) = source.filter(|_| self.doc.keeps_file()) {
            self.doc = Document::new(source);
            let content = Arc::new(self.doc.content().clone());
            if let Some(lines) = &self.lines {
                let change = Change {
                    at: 0,
                    removed: 0,
                    inserted: 0,
                };
                lines.edit(content, change);
            }
        } else {
            self.doc.set_saved();
        }
    }
}

/// Columns that a character takes.
pub fn columns(c: char) -> usize {
    width(c)
}

#[cfg(test)]
mod tests {
    use super::super::bytes::{Disk, Memory};
    use super::super::save::{Failure, Files, Progress, save};
    use super::*;
    use std::fs;
    use std::path::Path;

    const FILES: Files = Files {
        replace: |new, target| fs::rename(new, target),
        links: |_| 1,
    };

    fn editor(bytes: impl Into<Vec<u8>>) -> Editor {
        Editor::new(Arc::new(Memory(bytes.into())), Some(Arc::new(|| {}))).unwrap()
    }

    fn bytes(editor: &Editor) -> Vec<u8> {
        Bytes::read(editor.content(), 0, editor.len() as usize).unwrap()
    }

    fn text(editor: &Editor) -> String {
        String::from_utf8(bytes(editor)).unwrap()
    }

    fn steps(editor: &mut Editor, steps: &[Move]) {
        for &step in steps {
            editor.step(step, false);
        }
    }

    #[test]
    fn typing_is_one_step_and_undo_brings_the_caret_back() {
        let mut e = editor("one\r\ntwo\r\n");
        steps(&mut e, &[Move::Down, Move::End]);
        for c in ["x", "é", "y"] {
            e.type_text(c).unwrap();
        }
        assert_eq!(text(&e), "one\r\ntwoxéy\r\n");
        e.new_line().unwrap();
        e.delete(true).unwrap();
        e.delete(true).unwrap();
        e.delete(true).unwrap();
        assert_eq!(text(&e), "one\r\ntwox\r\n");
        // The three deletions are one step, and so are the letters.
        assert!(e.undo());
        assert_eq!(text(&e), "one\r\ntwoxéy\r\n\r\n");
        assert!(e.undo() && e.undo());
        assert_eq!((text(&e).as_str(), e.caret()), ("one\r\ntwo\r\n", 8));
        assert!(!e.undo() && !e.dirty());
        while e.redo() {}
        assert_eq!(text(&e), "one\r\ntwox\r\n");
        assert!(e.dirty());
    }

    #[test]
    fn deleting_and_replacing_a_selection() {
        let mut e = editor("alpha beta gamma");
        e.step(Move::WordRight, false);
        e.step(Move::WordRight, true);
        assert_eq!(e.copy().unwrap(), "beta ");
        e.paste("x\ny").unwrap();
        assert_eq!(text(&e), "alpha x\r\nygamma");
        e.delete(false).unwrap();
        e.delete(false).unwrap();
        assert_eq!(text(&e), "alpha x\r\nymma");
        e.undo();
        assert_eq!(text(&e), "alpha x\r\nygamma");
        e.undo();
        assert_eq!(
            (text(&e).as_str(), e.selection()),
            ("alpha beta gamma", 6..11)
        );
        e.select_all();
        e.type_text("z").unwrap();
        assert_eq!(text(&e), "z");
    }

    #[test]
    fn all_places_are_replaced_as_one_step() {
        let mut e = editor("one two one\nonetwo");
        let go = std::sync::atomic::AtomicBool::new(false);
        let finder = super::super::Finder::text("ONE", false, e.reading()).unwrap();
        let found = finder.find_all(e.content(), &go).unwrap().unwrap();
        e.select(4..7);
        e.replace_all(&found, &e.replacement("three", false).unwrap())
            .unwrap();
        assert_eq!(
            (text(&e).as_str(), e.caret()),
            ("three two three\nthreetwo", 9)
        );
        assert!(e.undo());
        assert_eq!(
            (text(&e).as_str(), e.selection()),
            ("one two one\nonetwo", 4..7)
        );
        e.replace_all(&found, b"").unwrap();
        assert_eq!(text(&e), " two \ntwo");
        e.undo();
        e.select(found[1].clone());
        e.replace(b"1").unwrap();
        assert_eq!(text(&e), "one two 1\nonetwo");
    }

    #[test]
    fn typing_over_stops_at_the_end_of_the_line() {
        let mut e = editor("ab\ncd");
        e.toggle_insert();
        for c in ["1", "2", "3"] {
            e.type_text(c).unwrap();
        }
        assert_eq!(text(&e), "123\ncd");
        e.undo();
        assert_eq!(text(&e), "ab\ncd");
    }

    #[test]
    fn digits_change_bytes_and_a_byte_is_undone_as_one() {
        let mut e = editor(vec![1, 1, 2, 3]);
        assert_eq!(e.view(), View::Hex);
        e.type_text("aB").unwrap();
        e.type_text("c").unwrap();
        assert_eq!(bytes(&e), [0xAB, 0xC1, 2, 3]);
        assert_eq!(e.rows(1).1, Some((0, 10 + 4)));
        e.undo();
        assert_eq!((bytes(&e), e.caret()), (vec![1, 1, 2, 3], 0));
        e.redo();
        assert_eq!(bytes(&e), [0xAB, 0xC1, 2, 3]);
        e.step(Move::Last, false);
        e.type_text("7f").unwrap();
        assert_eq!(bytes(&e), [0xAB, 0xC1, 2, 3, 0x7F]);
        e.toggle_insert();
        e.step(Move::First, false);
        e.type_text("99").unwrap();
        assert_eq!(bytes(&e), [0x99, 0xAB, 0xC1, 2, 3, 0x7F]);
        e.set_region(Region::Characters);
        e.type_text("A").unwrap();
        assert_eq!(bytes(&e)[..3], [0x99, 0x41, 0xAB]);
        e.set_region(Region::Digits);
        e.select(0..2);
        assert_eq!(e.copy().unwrap(), "99 41");
        assert!(e.paste("no").is_err());
        e.paste("0x01, 0203").unwrap();
        assert_eq!(bytes(&e)[..4], [1, 2, 3, 0xAB]);
    }

    #[test]
    fn the_hex_view_shows_offsets_bytes_and_characters() {
        let mut e = editor((0x3A..0x3A + 18).collect::<Vec<u8>>());
        e.set_view(View::Hex);
        e.select(7..17);
        let (rows, caret) = e.rows(5);
        assert_eq!(
            rows[0].text,
            "00000000  3A 3B 3C 3D 3E 3F 40 41  42 43 44 45 46 47 48 49  :;<=>?@ABCDEFGHI"
        );
        let marked: Vec<&str> = rows[0]
            .marks
            .iter()
            .map(|m| &rows[0].text[m.clone()])
            .collect();
        assert_eq!(marked, ["41  42 43 44 45 46 47 48 49", "ABCDEFGHI"]);
        assert_eq!((rows.len(), caret), (2, Some((1, 13))));
        // Both sides can be clicked.
        e.point(0, 10 + 3 * 8 + 1, false);
        assert_eq!((e.caret(), e.region()), (8, Region::Digits));
        e.point(1, 10 + hex::WIDTH + 2 + 1, false);
        assert_eq!((e.caret(), e.region()), (17, Region::Characters));
    }

    #[test]
    fn the_caret_keeps_its_column_and_stays_visible() {
        let mut e = editor("long line\nab\nlong line\n");
        e.set_size(20, 2);
        e.step(Move::End, false);
        steps(&mut e, &[Move::Down, Move::Down]);
        assert_eq!(e.caret(), 22);
        let (rows, caret) = e.rows(2);
        assert_eq!((rows[0].text.as_str(), caret), ("ab", Some((1, 9))));
        steps(&mut e, &[Move::Down, Move::Down]);
        assert_eq!((e.caret(), e.rows(9).0.len()), (23, 2));
        e.step(Move::First, false);
        assert_eq!(e.rows(1).0[0].text, "long line");
        e.point(1, 9, true);
        assert_eq!(e.selection(), 0..12);
        assert_eq!(e.rows(1).0[0].marks.first(), Some(&(0..10)));
    }

    #[test]
    fn a_long_row_scrolls_sideways_or_wraps() {
        let mut e = editor("x".repeat(100));
        e.set_size(20, 5);
        e.step(Move::End, false);
        assert_eq!((e.caret(), e.left()), (100, 85));
        e.set_wrap(true);
        assert_eq!((e.left(), e.rows(9).0.len()), (0, 5));
    }

    #[test]
    fn words_are_passed_and_selected() {
        let mut e = editor("one  two.three\nfour");
        let mut stops = Vec::new();
        for _ in 0..6 {
            e.step(Move::WordRight, false);
            stops.push(e.caret());
        }
        assert_eq!(stops, [5, 8, 9, 14, 15, 19]);
        stops.clear();
        for _ in 0..6 {
            e.step(Move::WordLeft, false);
            stops.push(e.caret());
        }
        assert_eq!(stops, [15, 14, 9, 8, 5, 0]);
        e.point(0, 6, false);
        e.select_word();
        assert_eq!(e.selection(), 5..8);
    }

    #[test]
    fn encodings_are_read_converted_and_undone() {
        let mut e = editor(*b"Gr\xFC\xDFe");
        assert_eq!(e.reading().encoding, Encoding::Windows1252);
        assert!(e.type_text("日").unwrap_err().contains("UTF-8"));
        e.step(Move::Last, false);
        e.convert(Encoding::Utf16Le, true).unwrap();
        let wide = "\u{FEFF}Grüße".encode_utf16().flat_map(u16::to_le_bytes);
        assert_eq!((bytes(&e), e.caret()), (wide.collect(), 12));
        assert!(e.marked());
        e.type_text("日").unwrap();
        assert_eq!(e.rows(1).0[0].text, "Grüße日");
        let error = e.convert(Encoding::Windows1252, false).unwrap_err();
        assert!(error.contains("日") && error.contains("12"), "{error}");
        e.undo();
        e.undo();
        assert_eq!(bytes(&e), b"Gr\xFC\xDFe");
        assert_eq!(e.reading().encoding, Encoding::Windows1252);
        e.redo();
        assert_eq!(e.reading().encoding, Encoding::Utf16Le);
        assert_eq!(e.rows(1).0[0].text, "Grüße");
        e.undo();
        e.set_encoding(Encoding::Windows1251);
        assert_eq!(e.rows(1).0[0].text, "GrьЯe");
        assert!(e.dirty() == e.can_undo());
        e.set_encoding(Encoding::Utf8);
        assert!(e.convert(Encoding::Utf16Le, true).is_err());
    }

    #[test]
    fn a_mark_that_goes_in_the_hex_view_is_text_no_more() {
        let mut e = editor(*b"\xEF\xBB\xBFabc");
        assert!(e.marked() && e.caret() == 3);
        e.set_view(View::Hex);
        e.select(0..3);
        e.delete(false).unwrap();
        e.set_view(View::Text);
        assert!(!e.marked());
        assert_eq!(e.rows(1).0[0].text, "abc");
    }

    fn position(e: &Editor) -> (u64, usize) {
        for _ in 0..1000 {
            if let (Some(line), Some(column)) = e.position() {
                return (line, column);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the lines were not counted");
    }

    #[test]
    fn line_and_column_follow_edits() {
        let mut e = editor("a\nbcd\n");
        e.step(Move::Last, false);
        assert_eq!(position(&e), (3, 1));
        e.paste("1\n2\né3").unwrap();
        assert_eq!(position(&e), (5, 3));
        e.undo();
        assert_eq!(position(&e), (3, 1));
    }

    /// Random edits, against a plain vector.
    #[test]
    fn many_edits_and_undoing_them_all() {
        let mut seed = 99_u64;
        let mut below = |limit: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as usize % limit.max(1)
        };
        let first: Vec<u8> = (0..200_000).map(|i| b"abc\n"[i % 4]).collect();
        let mut plain = first.clone();
        let mut e = editor(first.clone());
        for _ in 0..500 {
            let at = below(plain.len());
            let end = (at + below(300)).min(plain.len());
            e.select(at as u64..end as u64);
            let new = "xy\n".repeat(below(60));
            plain.splice(at..end, new.bytes());
            e.line_break = "\n";
            e.paste(&new).unwrap();
        }
        assert!(bytes(&e) == plain);
        while e.undo() {}
        assert!(bytes(&e) == first && !e.dirty());
        while e.redo() {}
        assert!(bytes(&e) == plain);
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let folder = crate::testing::temp_root().join(name);
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn open(path: &Path) -> (Editor, super::super::bytes::Stamp) {
        let disk = Disk::open(path).unwrap();
        let stamp = disk.stamp();
        (
            Editor::new(Arc::new(disk), Some(Arc::new(|| {}))).unwrap(),
            stamp,
        )
    }

    #[test]
    fn a_file_is_saved_and_undo_goes_past_that() {
        let folder = folder("edit-save");
        let path = folder.join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let (mut e, stamp) = open(&path);
        e.type_text("x").unwrap();
        let progress = Progress::default();
        let now = save(e.content(), &path, Some(stamp), &FILES, &progress).unwrap();
        e.saved(Some(Arc::new(Disk::open(&path).unwrap())));
        assert_eq!(fs::read(&path).unwrap(), b"xone\n");
        assert!(!e.dirty());
        assert!(e.undo() && e.dirty());
        // Not over what another program wrote.
        fs::write(&path, "other").unwrap();
        let result = save(e.content(), &path, Some(now), &FILES, &progress);
        assert_eq!(result, Err(Failure::Changed));
        assert_eq!(fs::read(&path).unwrap(), b"other");
        save(e.content(), &path, None, &FILES, &progress).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"one\n");
        progress
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let result = save(e.content(), &path, None, &FILES, &progress);
        assert_eq!(result, Err(Failure::Cancelled));
        // Nothing else is left there.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_large_file_is_edited_where_it_is() {
        let folder = folder("edit-large");
        let path = folder.join("large.txt");
        let line = b"0123456789abcde\n";
        fs::write(&path, line.repeat(IN_MEMORY as usize / 16 + 10)).unwrap();
        let (mut e, stamp) = open(&path);
        e.step(Move::Last, false);
        e.type_text("end").unwrap();
        // Others cannot write to it now.
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        e.step(Move::First, false);
        e.type_text("start").unwrap();
        assert!(e.forgets());
        save(
            e.content(),
            &path,
            Some(stamp),
            &FILES,
            &Progress::default(),
        )
        .unwrap();
        e.saved(Some(Arc::new(Disk::open(&path).unwrap())));
        assert!(!e.dirty() && !e.can_undo());
        // Many places, without the file in memory.
        let go = std::sync::atomic::AtomicBool::new(false);
        let finder = super::super::Finder::text("cde\n", true, e.reading()).unwrap();
        let found = finder.find_all(e.content(), &go).unwrap().unwrap();
        assert_eq!(found.len(), IN_MEMORY as usize / 16 + 10);
        let before = e.len();
        e.replace_all(&found, b"CDEF\n").unwrap();
        assert_eq!(e.len(), before + found.len() as u64);
        assert_eq!(e.rows(1).0[0].text, "start0123456789abCDEF");
        e.undo();
        let saved = fs::read(&path).unwrap();
        assert!(bytes(&e) == saved);
        assert_eq!(saved.len() as u64, stamp.len + 8);
        assert!(saved.starts_with(b"start0123") && saved.ends_with(b"cde\nend"));
        assert_eq!(e.rows(1).0[0].text, "start0123456789abcde");
        drop(e);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_that_others_change_is_not_edited() {
        let folder = folder("edit-changed");
        let path = folder.join("a.txt");
        fs::write(&path, "one\n").unwrap();
        let (mut e, _) = open(&path);
        fs::write(&path, "longer than before\n").unwrap();
        assert!(e.type_text("x").unwrap_err().contains("another program"));
        assert!(!e.dirty());
        drop(e);
        fs::remove_dir_all(&folder).unwrap();
    }
}
