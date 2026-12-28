//! Files as bytes that are read at any place, and the text that is searched
//! for in them.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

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
    fn unit(self) -> u64 {
        match self {
            Encoding::Utf16Le | Encoding::Utf16Be => 2,
            _ => 1,
        }
    }
}

/// Windows-1252 characters for bytes 0x80–0x9F; the rest map to Latin-1.
const CP1252: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž', '\u{8F}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}', 'ž', 'Ÿ',
];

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
