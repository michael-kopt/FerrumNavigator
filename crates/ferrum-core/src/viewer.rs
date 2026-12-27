//! Bounded, streaming file viewing: text in several encodings, wrapped or
//! not, or a hex dump. Only the bytes that the visible rows need are read,
//! through a small block cache, so the size of the file does not matter.
//!
//! Positions are byte offsets. The top of the view is always the start of a
//! row; moving up scans back at most [`MAX_LINE`] bytes for a line start, so a
//! file without line breaks costs the same as any other.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes read per cache block.
const BLOCK: u64 = 64 * 1024;
/// Blocks kept in the cache.
const CACHED_BLOCKS: usize = 16;
/// How far back to look for the start of a line.
pub const MAX_LINE: u64 = 64 * 1024;
/// Characters in a row when lines are not wrapped.
pub const MAX_ROW: usize = 1024;
/// Bytes per hex row.
pub const HEX_ROW: u64 = 16;
/// Bytes sampled to guess the encoding.
const SAMPLE: usize = 64 * 1024;

/// Random-access bytes.
pub trait Source {
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Reads up to `buf.len()` bytes at `offset`; fewer only at the end.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
}

impl<S: Source + ?Sized> Source for Box<S> {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(offset, buf)
    }
}

/// A file opened for reading. Std opens files with full sharing, so the
/// file can still be changed or deleted by others while it is viewed.
#[derive(Debug)]
pub struct FileSource {
    file: File,
    len: u64,
}

impl FileSource {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if metadata.is_dir() {
            return Err(io::Error::other("this is a folder"));
        }
        Ok(Self {
            file,
            len: metadata.len(),
        })
    }
}

impl Source for FileSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.file.seek(SeekFrom::Start(offset))?;
        let mut total = 0;
        while total < buf.len() {
            match self.file.read(&mut buf[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(total)
    }
}

/// Bytes in memory, for tests and previews.
#[derive(Debug)]
pub struct Memory(pub Vec<u8>);

impl Source for Memory {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = (offset as usize).min(self.0.len());
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        Ok(n)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

impl Encoding {
    pub const ALL: [Encoding; 4] = [
        Encoding::Utf8,
        Encoding::Utf16Le,
        Encoding::Utf16Be,
        Encoding::Windows1252,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Windows1252 => "Windows-1252",
        }
    }

    /// The next encoding in [`Encoding::ALL`], wrapping around.
    pub fn next(self) -> Encoding {
        let i = Encoding::ALL.iter().position(|&e| e == self).unwrap_or(0);
        Encoding::ALL[(i + 1) % Encoding::ALL.len()]
    }

    fn unit(self) -> u64 {
        match self {
            Encoding::Utf16Le | Encoding::Utf16Be => 2,
            _ => 1,
        }
    }

    fn bom(self) -> &'static [u8] {
        match self {
            Encoding::Utf8 => &[0xEF, 0xBB, 0xBF],
            Encoding::Utf16Le => &[0xFF, 0xFE],
            Encoding::Utf16Be => &[0xFE, 0xFF],
            Encoding::Windows1252 => &[],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Text,
    Hex,
}

/// Guesses the encoding of `sample`, the start of a file, and whether it
/// looks like binary data, which is better shown as hex.
pub fn detect(sample: &[u8]) -> (Encoding, bool) {
    for encoding in [Encoding::Utf8, Encoding::Utf16Le, Encoding::Utf16Be] {
        if sample.starts_with(encoding.bom()) {
            return (encoding, false);
        }
    }
    let pairs = sample.len() / 2;
    if pairs >= 2 {
        let even = sample.iter().step_by(2).filter(|&&b| b == 0).count();
        let odd = sample
            .iter()
            .skip(1)
            .step_by(2)
            .filter(|&&b| b == 0)
            .count();
        // Mostly ASCII text in UTF-16 has a zero in every other byte.
        if odd * 10 >= pairs * 3 && even * 20 <= pairs {
            return (Encoding::Utf16Le, false);
        }
        if even * 10 >= pairs * 3 && odd * 20 <= pairs {
            return (Encoding::Utf16Be, false);
        }
    }
    let controls = sample
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B))
        .count();
    let binary = sample.contains(&0) || controls * 20 > sample.len();
    let utf8 = match std::str::from_utf8(sample) {
        Ok(_) => true,
        // A character cut off by the end of the sample is fine.
        Err(error) => error.error_len().is_none(),
    };
    let encoding = if utf8 && !binary {
        Encoding::Utf8
    } else {
        Encoding::Windows1252
    };
    (encoding, binary)
}

/// Windows-1252 characters for bytes 0x80–0x9F; the rest map to Latin-1.
const CP1252: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

/// Decodes one character at `pos`. Returns `None` when the bytes end inside
/// a character and more may follow; at the end of the file a cut-off
/// character becomes U+FFFD.
fn decode(encoding: Encoding, bytes: &[u8], pos: usize, at_eof: bool) -> Option<(char, usize)> {
    let rest = &bytes[pos..];
    let first = *rest.first()?;
    let short = |need: usize| {
        if rest.len() < need {
            if at_eof {
                Some(Some(('\u{FFFD}', rest.len())))
            } else {
                Some(None)
            }
        } else {
            None
        }
    };
    match encoding {
        Encoding::Windows1252 => Some(match first {
            0x80..=0x9F => (CP1252[usize::from(first - 0x80)], 1),
            _ => (char::from(first), 1),
        }),
        Encoding::Utf8 => {
            let (need, min, init) = match first {
                0x00..=0x7F => return Some((char::from(first), 1)),
                0xC2..=0xDF => (2, 0x80, u32::from(first & 0x1F)),
                0xE0..=0xEF => (3, 0x800, u32::from(first & 0x0F)),
                0xF0..=0xF4 => (4, 0x10000, u32::from(first & 0x07)),
                _ => return Some(('\u{FFFD}', 1)),
            };
            let mut value = init;
            for i in 1..need {
                match rest.get(i) {
                    Some(&b) if b & 0xC0 == 0x80 => value = (value << 6) | u32::from(b & 0x3F),
                    Some(_) => return Some(('\u{FFFD}', 1)),
                    None if at_eof => return Some(('\u{FFFD}', 1)),
                    None => return None,
                }
            }
            match char::from_u32(value) {
                Some(c) if value >= min => Some((c, need)),
                _ => Some(('\u{FFFD}', 1)),
            }
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            if let Some(cut) = short(2) {
                return cut;
            }
            let unit = |i: usize| {
                let pair = [rest[i], rest[i + 1]];
                if encoding == Encoding::Utf16Le {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            };
            let high = unit(0);
            match high {
                0xD800..=0xDBFF => {
                    if let Some(cut) = short(4) {
                        return cut.map(|_| ('\u{FFFD}', 2));
                    }
                    let low = unit(2);
                    if (0xDC00..=0xDFFF).contains(&low) {
                        let value = 0x10000
                            + ((u32::from(high) - 0xD800) << 10)
                            + (u32::from(low) - 0xDC00);
                        Some((char::from_u32(value).unwrap_or('\u{FFFD}'), 4))
                    } else {
                        Some(('\u{FFFD}', 2))
                    }
                }
                0xDC00..=0xDFFF => Some(('\u{FFFD}', 2)),
                _ => Some((char::from_u32(u32::from(high)).unwrap_or('\u{FFFD}'), 2)),
            }
        }
    }
}

/// One visible row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Byte range the row shows, line break included.
    pub start: u64,
    pub end: u64,
    pub text: String,
    /// Column ranges to highlight (the current search match).
    pub marks: Vec<Range<usize>>,
}

/// A laid-out text row: its characters and the byte offset of each.
struct Laid {
    text: String,
    cells: Vec<u64>,
    next: u64,
}

/// Rows of a file, read on demand.
#[allow(missing_debug_implementations)]
pub struct Document<S: Source> {
    source: S,
    len: u64,
    encoding: Encoding,
    /// After the byte-order mark, if the file has one for `encoding`.
    data_start: u64,
    blocks: HashMap<u64, Vec<u8>>,
    recent: Vec<u64>,
    error: Option<String>,
}

impl<S: Source> Document<S> {
    fn new(source: S) -> Self {
        let len = source.len();
        let mut document = Self {
            source,
            len,
            encoding: Encoding::Utf8,
            data_start: 0,
            blocks: HashMap::new(),
            recent: Vec::new(),
            error: None,
        };
        let _ = document.read(0, SAMPLE as u64);
        document
    }

    fn set_encoding(&mut self, encoding: Encoding) {
        self.encoding = encoding;
        let bom = encoding.bom();
        let head = self.read(0, bom.len() as u64);
        self.data_start = if !bom.is_empty() && head == bom {
            bom.len() as u64
        } else {
            0
        };
    }

    fn block(&mut self, index: u64) -> Option<&Vec<u8>> {
        if !self.blocks.contains_key(&index) {
            let start = index * BLOCK;
            let mut buf = vec![0; BLOCK.min(self.len.saturating_sub(start)) as usize];
            match self.source.read_at(start, &mut buf) {
                Ok(n) => buf.truncate(n),
                Err(error) => {
                    self.error = Some(error.to_string());
                    return None;
                }
            }
            if self.recent.len() >= CACHED_BLOCKS {
                let old = self.recent.remove(0);
                self.blocks.remove(&old);
            }
            self.blocks.insert(index, buf);
        }
        self.recent.retain(|&b| b != index);
        self.recent.push(index);
        self.blocks.get(&index)
    }

    /// Up to `count` bytes at `start`; fewer at the end of the file, or
    /// where it could not be read (the error is kept for the status line).
    fn read(&mut self, start: u64, count: u64) -> Vec<u8> {
        let end = start.saturating_add(count).min(self.len);
        let mut out = Vec::with_capacity(end.saturating_sub(start) as usize);
        let mut pos = start;
        while pos < end {
            let index = pos / BLOCK;
            let Some(block) = self.block(index) else {
                break;
            };
            let from = (pos - index * BLOCK) as usize;
            if from >= block.len() {
                break; // The file is shorter than it was.
            }
            let to = (block.len() as u64).min(end - index * BLOCK) as usize;
            out.extend_from_slice(&block[from..to]);
            pos = index * BLOCK + to as u64;
        }
        out
    }

    fn unit(&self) -> u64 {
        self.encoding.unit()
    }

    /// Rounds `pos` down to a code-unit boundary.
    fn align(&self, pos: u64) -> u64 {
        let pos = pos.max(self.data_start);
        pos - (pos - self.data_start) % self.unit()
    }

    /// Lays out the text row starting at `start`, at most `columns` wide.
    fn layout(&mut self, start: u64, columns: usize) -> Laid {
        let window = columns as u64 * 4 + 16;
        let bytes = self.read(start, window);
        let at_eof = start + bytes.len() as u64 >= self.len;
        let mut text = String::new();
        let mut cells = Vec::new();
        let mut pos = 0;
        let mut column = 0;
        while let Some((c, n)) = decode(self.encoding, &bytes, pos, at_eof) {
            if c == '\n' {
                pos += n;
                break;
            }
            if c == '\r' {
                pos += n;
                if let Some(('\n', m)) = decode(self.encoding, &bytes, pos, at_eof) {
                    pos += m;
                }
                break;
            }
            if column >= columns {
                break;
            }
            let offset = start + pos as u64;
            if c == '\t' {
                let tab = crate::tuning::numbers().tab_width as usize;
                let width = (tab - column % tab).min(columns - column);
                for _ in 0..width {
                    text.push(' ');
                    cells.push(offset);
                }
                column += width;
            } else {
                text.push(if c.is_control() { '·' } else { c });
                cells.push(offset);
                column += 1;
            }
            pos += n;
        }
        Laid {
            text,
            cells,
            next: start + pos as u64,
        }
    }

    /// Start of the line containing `pos`, looking back at most [`MAX_LINE`].
    /// The flag is false when no line break was found that far back.
    fn line_start(&mut self, pos: u64) -> (u64, bool) {
        let unit = self.unit();
        let low = self.align(pos.saturating_sub(MAX_LINE).max(self.data_start) + unit - 1);
        if pos <= low {
            return (low, low == self.data_start);
        }
        // One unit past `pos` tells a CR of a CRLF from a lone CR.
        let bytes = self.read(low, pos - low + unit);
        let at = |i: usize| -> Option<u16> {
            let pair = bytes.get(i..i + unit as usize)?;
            Some(match self.encoding {
                Encoding::Utf16Le => u16::from_le_bytes([pair[0], pair[1]]),
                Encoding::Utf16Be => u16::from_be_bytes([pair[0], pair[1]]),
                _ => u16::from(pair[0]),
            })
        };
        let mut i = (pos - low) as usize;
        while i >= unit as usize {
            i -= unit as usize;
            match at(i) {
                Some(0x0A) => return (low + (i as u64) + unit, true),
                Some(0x0D) if at(i + unit as usize) != Some(0x0A) => {
                    return (low + (i as u64) + unit, true);
                }
                _ => {}
            }
        }
        (low, low == self.data_start)
    }

    /// Moves `pos` forward to the start of a character.
    fn snap(&mut self, pos: u64) -> u64 {
        let pos = self.align(pos);
        if self.encoding != Encoding::Utf8 {
            return pos;
        }
        let head = self.read(pos, 4);
        pos + head
            .iter()
            .take(3)
            .take_while(|&&b| b & 0xC0 == 0x80)
            .count() as u64
    }
}

/// What a viewer window shows: the document, the mode and the top row.
#[allow(missing_debug_implementations)]
pub struct Viewer<S: Source> {
    doc: Document<S>,
    mode: Mode,
    wrap: bool,
    columns: usize,
    top: u64,
    found: Option<Range<u64>>,
}

impl<S: Source> Viewer<S> {
    /// Opens `source`, guessing the encoding; binary data starts as hex.
    pub fn new(source: S) -> Self {
        let mut doc = Document::new(source);
        let sample = doc.read(0, SAMPLE as u64);
        let (encoding, binary) = detect(&sample);
        doc.set_encoding(encoding);
        let top = doc.data_start;
        Self {
            doc,
            mode: if binary { Mode::Hex } else { Mode::Text },
            wrap: true,
            columns: 80,
            top,
            found: None,
        }
    }

    pub fn len(&self) -> u64 {
        self.doc.len
    }

    pub fn is_empty(&self) -> bool {
        self.doc.len == 0
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn encoding(&self) -> Encoding {
        self.doc.encoding
    }

    pub fn wrap(&self) -> bool {
        self.wrap
    }

    pub fn top(&self) -> u64 {
        self.top
    }

    pub fn found(&self) -> Option<Range<u64>> {
        self.found.clone()
    }

    /// The last read error, if any part of the file could not be read.
    pub fn error(&self) -> Option<&str> {
        self.doc.error.as_deref()
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.top = self.align(self.top);
    }

    pub fn set_encoding(&mut self, encoding: Encoding) {
        self.doc.set_encoding(encoding);
        self.top = self.align(self.top);
    }

    pub fn set_wrap(&mut self, wrap: bool) {
        self.wrap = wrap;
        self.top = self.align(self.top);
    }

    /// The window's width in characters, used when wrapping.
    pub fn set_columns(&mut self, columns: usize) {
        let columns = columns.max(8);
        if columns != self.columns {
            self.columns = columns;
            if self.wrap {
                self.top = self.align(self.top);
            }
        }
    }

    fn row_columns(&self) -> usize {
        if self.wrap { self.columns } else { MAX_ROW }
    }

    /// Start of the row that contains `pos`.
    fn align(&mut self, pos: u64) -> u64 {
        match self.mode {
            Mode::Hex => pos.min(self.doc.len.saturating_sub(1)) / HEX_ROW * HEX_ROW,
            Mode::Text => {
                let start = self.doc.data_start;
                if pos >= self.doc.len {
                    return self.prev_row(self.doc.len).unwrap_or(start);
                }
                let pos = self.doc.align(pos);
                let (mut row, exact) = self.doc.line_start(pos);
                if !exact {
                    // Inside a very long line: start a row here.
                    return self.doc.snap(pos);
                }
                let columns = self.row_columns();
                loop {
                    let next = self.doc.layout(row, columns).next;
                    if next > pos || next == row {
                        return row;
                    }
                    row = next;
                }
            }
        }
    }

    fn next_row(&mut self, row: u64) -> Option<u64> {
        let next = match self.mode {
            Mode::Hex => row + HEX_ROW,
            Mode::Text => self.doc.layout(row, self.row_columns()).next,
        };
        (next > row && next < self.doc.len).then_some(next)
    }

    fn prev_row(&mut self, row: u64) -> Option<u64> {
        match self.mode {
            Mode::Hex => (row > 0).then(|| (row - 1) / HEX_ROW * HEX_ROW),
            Mode::Text => {
                if row <= self.doc.data_start {
                    return None;
                }
                let columns = self.row_columns();
                let unit = self.doc.unit();
                let (mut start, exact) = self.doc.line_start(row - unit);
                if !exact {
                    // Inside a very long line: step back about one row.
                    let back = row.saturating_sub(columns as u64 * unit);
                    return Some(self.doc.snap(back.max(self.doc.data_start)));
                }
                loop {
                    let next = self.doc.layout(start, columns).next;
                    if next >= row || next == start {
                        return Some(start);
                    }
                    start = next;
                }
            }
        }
    }

    /// The highest top that still fills `visible` rows.
    fn max_top(&mut self, visible: usize) -> u64 {
        let first = match self.mode {
            Mode::Hex => 0,
            Mode::Text => self.doc.data_start,
        };
        if self.doc.len <= first {
            return first;
        }
        let mut top = self.align(self.doc.len);
        for _ in 1..visible {
            match self.prev_row(top) {
                Some(row) => top = row,
                None => break,
            }
        }
        top
    }

    pub fn down(&mut self, rows: usize, visible: usize) {
        for _ in 0..rows {
            match self.next_row(self.top) {
                Some(next) => self.top = next,
                None => break,
            }
        }
        self.top = self.top.min(self.max_top(visible));
    }

    pub fn up(&mut self, rows: usize) {
        for _ in 0..rows {
            match self.prev_row(self.top) {
                Some(row) => self.top = row,
                None => break,
            }
        }
    }

    pub fn home(&mut self) {
        self.top = match self.mode {
            Mode::Hex => 0,
            Mode::Text => self.doc.data_start,
        };
    }

    pub fn end(&mut self, visible: usize) {
        self.top = self.max_top(visible);
    }

    /// Moves to a fraction of the file, as when dragging a scroll bar.
    pub fn seek_fraction(&mut self, fraction: f64, visible: usize) {
        let pos = (self.doc.len as f64 * fraction.clamp(0.0, 1.0)) as u64;
        self.go_to(pos, visible);
    }

    /// Shows the row with the byte at `pos` at the top, or the last page.
    pub fn go_to(&mut self, pos: u64, visible: usize) {
        self.top = self.align(pos);
        self.top = self.top.min(self.max_top(visible));
    }

    /// The top's position as a fraction of the file.
    pub fn fraction(&self) -> f64 {
        if self.doc.len == 0 {
            0.0
        } else {
            self.top as f64 / self.doc.len as f64
        }
    }

    /// Up to `count` rows from the top.
    pub fn rows(&mut self, count: usize) -> Vec<Row> {
        let mut rows = Vec::with_capacity(count);
        let mut start = self.top;
        let columns = self.row_columns();
        while rows.len() < count
            && (start < self.doc.len || (rows.is_empty() && self.mode == Mode::Text))
        {
            let row = match self.mode {
                Mode::Hex => self.hex_row(start),
                Mode::Text => {
                    let laid = self.doc.layout(start, columns);
                    let marks = match &self.found {
                        Some(found) => {
                            let cols: Vec<usize> = (0..laid.cells.len())
                                .filter(|&i| found.contains(&laid.cells[i]))
                                .collect();
                            match (cols.first(), cols.last()) {
                                (Some(&a), Some(&b)) => std::iter::once(a..b + 1).collect(),
                                _ => Vec::new(),
                            }
                        }
                        None => Vec::new(),
                    };
                    Row {
                        start,
                        end: laid.next,
                        text: laid.text,
                        marks,
                    }
                }
            };
            if row.end <= start {
                if rows.is_empty() {
                    rows.push(row);
                }
                break;
            }
            start = row.end;
            rows.push(row);
        }
        rows
    }

    fn hex_row(&mut self, start: u64) -> Row {
        let bytes = self.doc.read(start, HEX_ROW);
        let digits = if self.doc.len > u64::from(u32::MAX) {
            12
        } else {
            8
        };
        let mut text = format!("{start:0digits$X}  ");
        let hex_at = text.len();
        for i in 0..HEX_ROW as usize {
            match bytes.get(i) {
                Some(b) => text.push_str(&format!("{b:02X} ")),
                None => text.push_str("   "),
            }
            if i == 7 {
                text.push(' ');
            }
        }
        text.push(' ');
        let chars_at = text.chars().count();
        for &b in &bytes {
            text.push(if (0x20..0x7F).contains(&b) {
                char::from(b)
            } else {
                '.'
            });
        }
        let mut marks = Vec::new();
        if let Some(found) = &self.found {
            let hits: Vec<usize> = (0..bytes.len())
                .filter(|&i| found.contains(&(start + i as u64)))
                .collect();
            if let (Some(&a), Some(&b)) = (hits.first(), hits.last()) {
                let col = |i: usize| hex_at + i * 3 + usize::from(i >= 8);
                marks.push(col(a)..col(b) + 2);
                marks.push(chars_at + a..chars_at + b + 1);
            }
        }
        Row {
            start,
            end: start + bytes.len() as u64,
            text,
            marks,
        }
    }

    /// Highlights a search match and scrolls to it unless it is visible.
    pub fn show_match(&mut self, found: Range<u64>, visible: usize) {
        let shown = self.rows(visible);
        let on_screen = shown
            .first()
            .zip(shown.last())
            .is_some_and(|(a, b)| found.start >= a.start && found.start < b.end.max(a.start + 1));
        if !on_screen {
            self.top = self.align(found.start);
            self.up(visible.min(3) / 3);
            self.top = self.top.min(self.max_top(visible));
        }
        self.found = Some(found);
    }

    pub fn clear_match(&mut self) {
        self.found = None;
    }

    /// Where a search continues: after the current match, or from the top.
    pub fn search_from(&self, backward: bool) -> u64 {
        match &self.found {
            Some(found) if backward => found.start,
            Some(found) => found.start + self.doc.unit(),
            None => self.top,
        }
    }

    /// The share of the file up to the end of the visible rows, 0–100.
    pub fn percent(&mut self, visible: usize) -> u32 {
        if self.doc.len == 0 {
            return 100;
        }
        let end = self.rows(visible).last().map_or(self.top, |r| r.end);
        (end.min(self.doc.len) * 100 / self.doc.len) as u32
    }
}

/// Text to search for, in the bytes of one encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Needle {
    units: Vec<u16>,
    encoding: Encoding,
    match_case: bool,
}

impl Needle {
    /// `None` when `text` is empty or cannot be written in `encoding`.
    pub fn new(text: &str, encoding: Encoding, match_case: bool) -> Option<Needle> {
        let units: Vec<u16> = match encoding {
            Encoding::Utf8 => text.bytes().map(u16::from).collect(),
            Encoding::Utf16Le | Encoding::Utf16Be => text.encode_utf16().collect(),
            Encoding::Windows1252 => text
                .chars()
                .map(|c| match u32::from(c) {
                    v @ (0..=0x7F | 0xA0..=0xFF) => Some(v as u16),
                    _ => CP1252.iter().position(|&x| x == c).map(|i| 0x80 + i as u16),
                })
                .collect::<Option<_>>()?,
        };
        (!units.is_empty()).then_some(Needle {
            units,
            encoding,
            match_case,
        })
    }

    /// Bytes per code unit; matches start at multiples of it.
    pub fn unit(&self) -> u64 {
        self.encoding.unit()
    }

    /// Length of a match in bytes.
    pub fn byte_len(&self) -> u64 {
        self.units.len() as u64 * self.encoding.unit()
    }

    pub(crate) fn matches_at(&self, bytes: &[u8], at: usize) -> bool {
        let unit = self.encoding.unit() as usize;
        let fold = |u: u16| {
            if !self.match_case && u < 0x80 {
                u16::from((u as u8).to_ascii_lowercase())
            } else {
                u
            }
        };
        self.units.iter().enumerate().all(|(i, &want)| {
            let p = at + i * unit;
            let Some(pair) = bytes.get(p..p + unit) else {
                return false;
            };
            let have = match self.encoding {
                Encoding::Utf16Le => u16::from_le_bytes([pair[0], pair[1]]),
                Encoding::Utf16Be => u16::from_be_bytes([pair[0], pair[1]]),
                _ => u16::from(pair[0]),
            };
            fold(have) == fold(want)
        })
    }
}

/// Finds `needle` from `from` forward, or before `from` backward, reading
/// the file in chunks. Returns the match offset; stops early when `cancel`
/// is set.
pub fn find(
    source: &mut impl Source,
    needle: &Needle,
    from: u64,
    backward: bool,
    cancel: &AtomicBool,
) -> io::Result<Option<u64>> {
    find_in_chunks(source, needle, from, backward, cancel, 1 << 20)
}

fn find_in_chunks(
    source: &mut impl Source,
    needle: &Needle,
    from: u64,
    backward: bool,
    cancel: &AtomicBool,
    chunk: u64,
) -> io::Result<Option<u64>> {
    let len = source.len();
    let unit = needle.encoding.unit();
    // A multiple of the code unit keeps candidates aligned with `from`.
    let chunk = chunk.max(unit) / unit * unit;
    let overlap = needle.byte_len() - 1;
    let mut buf = Vec::new();
    let mut fill = |source: &mut dyn Source, start: u64, count: u64| -> io::Result<Vec<u8>> {
        buf.resize(count as usize, 0);
        let n = source.read_at(start, &mut buf)?;
        Ok(buf[..n].to_vec())
    };
    if !backward {
        let mut start = from;
        while start < len {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let span = chunk.min(len - start);
            let bytes = fill(source, start, span + overlap)?;
            if let Some(i) = (0..span)
                .step_by(unit as usize)
                .find(|&i| needle.matches_at(&bytes, i as usize))
            {
                return Ok(Some(start + i));
            }
            start += span;
        }
    } else {
        let floor = from % unit;
        let mut end = from.min(len);
        while end > floor {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let start = end.saturating_sub(chunk).max(floor);
            let bytes = fill(source, start, end - start + overlap)?;
            let span = (end - start) as usize;
            if let Some(i) = (0..span)
                .step_by(unit as usize)
                .rev()
                .find(|&i| needle.matches_at(&bytes, i))
            {
                return Ok(Some(start + i as u64));
            }
            end = start;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_position_is_found_again_in_a_file_that_grew() {
        let text = "one\ntwo\nthree\nfour\nfive\n";
        let mut old = viewer(text.as_bytes());
        old.down(2, 2);
        let mut new = viewer(format!("{text}six\n").as_bytes());
        new.go_to(old.top(), 2);
        assert_eq!(texts(&mut new, 2), ["three", "four"]);
        let mut shorter = viewer(b"one\ntwo\n");
        shorter.go_to(old.top(), 2);
        assert_eq!(texts(&mut shorter, 2)[0], "one");
    }

    fn viewer(text: &[u8]) -> Viewer<Memory> {
        Viewer::new(Memory(text.to_vec()))
    }

    fn texts(v: &mut Viewer<Memory>, count: usize) -> Vec<String> {
        v.rows(count).into_iter().map(|r| r.text).collect()
    }

    fn utf16le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn detects_encodings_and_binary_data() {
        assert_eq!(detect(b"\xEF\xBB\xBFhi"), (Encoding::Utf8, false));
        assert_eq!(detect(b"\xFF\xFEh\0"), (Encoding::Utf16Le, false));
        assert_eq!(detect(b"\xFE\xFF\0h"), (Encoding::Utf16Be, false));
        assert_eq!(detect(&utf16le("hello world")), (Encoding::Utf16Le, false));
        assert_eq!(detect("naïve café".as_bytes()), (Encoding::Utf8, false));
        assert_eq!(detect(b"caf\xE9 cr\xE8me"), (Encoding::Windows1252, false));
        assert_eq!(
            detect(b"MZ\x90\0\x03\0\0\0\x04\0\0\0"),
            (Encoding::Windows1252, true)
        );
        assert_eq!(detect(b""), (Encoding::Utf8, false));
    }

    #[test]
    fn lays_out_lines_tabs_and_controls() {
        let mut v = viewer(b"one\r\ntwo\rthree\n\ta\tb\x01\n");
        assert_eq!(
            texts(&mut v, 10),
            ["one", "two", "three", "        a       b·"]
        );
        let mut v = viewer(b"last line without break");
        assert_eq!(texts(&mut v, 10), ["last line without break"]);
        let mut v = viewer(b"");
        assert_eq!(texts(&mut v, 10), [""]);
    }

    #[test]
    fn wraps_at_the_window_width() {
        let mut v = viewer(b"abcdefghijklmnopqrst\nxy\n");
        v.set_columns(8);
        assert_eq!(texts(&mut v, 10), ["abcdefgh", "ijklmnop", "qrst", "xy"]);
        v.set_wrap(false);
        assert_eq!(texts(&mut v, 10), ["abcdefghijklmnopqrst", "xy"]);
    }

    #[test]
    fn skips_the_byte_order_mark_and_decodes_utf16() {
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(utf16le("Grüße\r\n😀 ok\n"));
        let mut v = viewer(&bytes);
        assert_eq!(v.encoding(), Encoding::Utf16Le);
        assert_eq!(texts(&mut v, 5), ["Grüße", "😀 ok"]);
        assert_eq!(v.top(), 2);
    }

    /// Walking down row by row and back up visits the same row starts.
    fn round_trip(v: &mut Viewer<Memory>) {
        v.home();
        let mut down = vec![v.top()];
        while let Some(next) = v.next_row(v.top) {
            v.top = next;
            down.push(next);
        }
        let mut up = vec![v.top()];
        while let Some(prev) = v.prev_row(v.top) {
            v.top = prev;
            up.push(prev);
        }
        up.reverse();
        assert_eq!(down, up);
    }

    #[test]
    fn scrolling_up_and_down_agree() {
        let text = "short\n\nα long line that wraps around several times ok\r\n\ttab\nend";
        let mut v = viewer(text.as_bytes());
        for wrap in [true, false] {
            v.set_wrap(wrap);
            v.set_columns(9);
            round_trip(&mut v);
        }
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(utf16le(text));
        let mut v = viewer(&bytes);
        v.set_columns(7);
        round_trip(&mut v);
        v.set_mode(Mode::Hex);
        round_trip(&mut v);
    }

    #[test]
    fn a_file_without_line_breaks_stays_bounded() {
        let bytes = vec![b'x'; (MAX_LINE * 3) as usize];
        let mut v = viewer(&bytes);
        v.set_wrap(false);
        v.end(10);
        let rows = v.rows(10);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows.last().unwrap().end, bytes.len() as u64);
        v.up(1);
        assert_eq!(v.top(), rows[0].start - MAX_ROW as u64);
    }

    #[test]
    fn end_and_page_down_stop_at_a_full_last_page() {
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let mut v = viewer(text.as_bytes());
        v.end(10);
        assert_eq!(texts(&mut v, 10).first().unwrap(), "line 90");
        v.home();
        v.down(1000, 10);
        assert_eq!(texts(&mut v, 1), ["line 90"]);
        v.up(5);
        assert_eq!(texts(&mut v, 1), ["line 85"]);
        assert_eq!(v.percent(10), 94);
        v.seek_fraction(0.5, 10);
        let top = texts(&mut v, 1);
        assert!(
            top[0].starts_with("line 4") || top[0].starts_with("line 5"),
            "{top:?}"
        );
    }

    #[test]
    fn hex_rows_show_offsets_bytes_and_matches() {
        let mut v = viewer(b"Hello, world!\0\x01\x02 and more");
        assert_eq!(v.mode(), Mode::Hex);
        let rows = v.rows(5);
        assert_eq!(
            rows[0].text,
            "00000000  48 65 6C 6C 6F 2C 20 77  6F 72 6C 64 21 00 01 02  Hello, world!..."
        );
        assert_eq!(
            rows[1].text.trim_end(),
            "00000010  20 61 6E 64 20 6D 6F 72  65                        and more"
        );
        v.show_match(7..12, 5);
        let rows = v.rows(1);
        let marked: Vec<&str> = rows[0]
            .marks
            .iter()
            .map(|m| &rows[0].text[m.clone()])
            .collect();
        assert_eq!(marked, ["77  6F 72 6C 64", "world"]);
    }

    #[test]
    fn text_matches_are_highlighted() {
        let mut v = viewer(b"a\tneedle here\n");
        v.show_match(2..8, 5);
        let row = &v.rows(1)[0];
        let marked: String = row
            .text
            .chars()
            .skip(row.marks[0].start)
            .take(row.marks[0].len())
            .collect();
        assert_eq!(marked, "needle");
    }

    #[test]
    fn finds_forward_backward_and_across_chunks() {
        let text = b"alpha Beta gamma beta delta";
        let mut source = Memory(text.to_vec());
        let cancel = AtomicBool::new(false);
        let needle = Needle::new("beta", Encoding::Utf8, false).unwrap();
        for chunk in [3, 5, 1 << 20] {
            let mut f = |from, back| {
                find_in_chunks(&mut source, &needle, from, back, &cancel, chunk).unwrap()
            };
            assert_eq!(f(0, false), Some(6));
            assert_eq!(f(7, false), Some(17));
            assert_eq!(f(18, false), None);
            assert_eq!(f(17, true), Some(6));
            assert_eq!(f(6, true), None);
            assert_eq!(f(27, true), Some(17));
        }
        let exact = Needle::new("beta", Encoding::Utf8, true).unwrap();
        assert_eq!(
            find(&mut source, &exact, 0, false, &cancel).unwrap(),
            Some(17)
        );
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(find(&mut source, &needle, 0, false, &cancel).unwrap(), None);
    }

    #[test]
    fn finds_in_utf16_and_windows_1252() {
        let cancel = AtomicBool::new(false);
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(utf16le("xx Grüße GRÜSSE"));
        let mut source = Memory(bytes);
        let needle = Needle::new("grüße", Encoding::Utf16Le, false).unwrap();
        for chunk in [4, 1 << 20] {
            assert_eq!(
                find_in_chunks(&mut source, &needle, 2, false, &cancel, chunk).unwrap(),
                Some(8)
            );
            assert_eq!(
                find_in_chunks(&mut source, &needle, 32, true, &cancel, chunk).unwrap(),
                Some(8)
            );
        }
        let mut source = Memory(b"price \x80 5".to_vec());
        let needle = Needle::new("€", Encoding::Windows1252, true).unwrap();
        assert_eq!(
            find(&mut source, &needle, 0, false, &cancel).unwrap(),
            Some(6)
        );
        assert!(Needle::new("日本", Encoding::Windows1252, true).is_none());
        assert!(Needle::new("", Encoding::Utf8, true).is_none());
    }

    #[test]
    fn invalid_utf8_shows_replacement_characters() {
        let mut v = viewer(b"ok \xC3\x28 \xE2\x82");
        v.set_encoding(Encoding::Utf8);
        assert_eq!(texts(&mut v, 1), ["ok \u{FFFD}( \u{FFFD}\u{FFFD}"]);
        v.set_encoding(Encoding::Windows1252);
        assert_eq!(texts(&mut v, 1), ["ok Ã( â‚"]);
    }
}
