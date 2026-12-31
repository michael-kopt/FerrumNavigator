//! TAR archives, plain or compressed as a whole. A plain one is read at any
//! place. A compressed one has to be unpacked from its start, once for the
//! index and again to get at a file; files are therefore taken in their
//! order wherever possible.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::archive::packed::{
    CHUNK, Each, GoOn, Item, Run, Session, Sink, stopped, unsupported_kind,
};
use crate::archive::unzip::Compression;
use crate::archive::zip::crc32;
use crate::archive::zip::{damaged, decode_name};
use crate::panel::entry::Attributes;

const BLOCK: usize = 512;
/// Long names and other notes on a file.
const MAX_NOTES: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 4_000_000;

#[derive(Debug, Clone, Copy)]
struct Slot {
    /// In the unpacked data.
    start: u64,
    size: u64,
    /// Its contents are there as they are.
    plain: bool,
}

#[derive(Debug)]
pub(crate) struct Files {
    list: Vec<Slot>,
    how: Compression,
}

/// What a header says about its file, apart from the type.
#[derive(Default)]
struct Notes {
    name: Option<String>,
    link: Option<String>,
    size: Option<u64>,
    modified: Option<SystemTime>,
    sparse: bool,
}

struct Stream<'a> {
    from: Box<dyn Read + Send>,
    at: u64,
    done: Arc<AtomicU64>,
    len: u64,
    go_on: &'a mut GoOn<'a>,
    asked: u64,
}

impl Stream<'_> {
    /// Fills `buf` as far as there is data.
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            match self.from.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        self.at = self.at.saturating_add(filled as u64);
        if self.at - self.asked >= 1024 * 1024 {
            self.asked = self.at;
            let done = u128::from(self.done.load(Ordering::Relaxed)) * 100;
            if !(self.go_on)((done / u128::from(self.len.max(1))).min(100) as u8) {
                return Err(stopped());
            }
        }
        Ok(filled)
    }

    fn skip(&mut self, count: u64) -> io::Result<()> {
        let mut left = count;
        let mut buf = vec![0; left.min(CHUNK as u64) as usize];
        while left > 0 {
            let part = left.min(buf.len() as u64) as usize;
            if self.fill(&mut buf[..part])? != part {
                return Err(damaged("it ends too early"));
            }
            left -= part as u64;
        }
        Ok(())
    }

    /// The contents of an entry that describes the next one.
    fn notes(&mut self, size: u64) -> io::Result<Vec<u8>> {
        if size > MAX_NOTES {
            return Err(damaged("a header is too large"));
        }
        let mut bytes = vec![0; size as usize];
        if self.fill(&mut bytes)? != bytes.len() {
            return Err(damaged("it ends too early"));
        }
        self.skip(padding(size))?;
        Ok(bytes)
    }
}

fn padding(size: u64) -> u64 {
    size.wrapping_neg() % BLOCK as u64
}

/// Whether the block can be the header of an entry.
fn is_header(block: &[u8; BLOCK]) -> bool {
    let sum = |signed: bool| {
        block.iter().enumerate().fold(0i64, |sum, (at, &byte)| {
            let byte = if (148..156).contains(&at) { b' ' } else { byte };
            // Some old programs added signed bytes.
            sum + if signed {
                i64::from(byte as i8)
            } else {
                i64::from(byte)
            }
        })
    };
    let noted = number(&block[148..156]).and_then(|n| i64::try_from(n).ok());
    noted.is_some_and(|n| n == sum(false) || n == sum(true))
}

/// Octal digits, or binary with the highest bit set.
fn number(field: &[u8]) -> Option<u64> {
    if field[0] & 0x80 != 0 {
        if field[0] != 0x80 {
            // Negative, or beyond any file.
            return None;
        }
        return field[1..].iter().try_fold(0u64, |value, &byte| {
            Some(value.checked_mul(256)? | u64::from(byte))
        });
    }
    let text = field.split(|&b| b == 0).next()?;
    let text = text.trim_ascii();
    text.iter().try_fold(0u64, |value, &byte| match byte {
        b'0'..=b'7' => value.checked_mul(8)?.checked_add(u64::from(byte - b'0')),
        _ => None,
    })
}

fn text(field: &[u8]) -> &[u8] {
    field.split(|&b| b == 0).next().unwrap_or_default()
}

/// The records of a PAX header: "length key=value\n".
fn pax(mut bytes: &[u8], notes: &mut Notes) -> Option<()> {
    while !bytes.is_empty() {
        let space = bytes.iter().position(|&b| b == b' ')?;
        let len: usize = std::str::from_utf8(&bytes[..space]).ok()?.parse().ok()?;
        let record = bytes.get(space + 1..len)?.strip_suffix(b"\n")?;
        bytes = &bytes[len..];
        let equals = record.iter().position(|&b| b == b'=')?;
        let (key, value) = (&record[..equals], &record[equals + 1..]);
        match key {
            b"path" => notes.name = Some(decode_name(value, None)),
            b"linkpath" => notes.link = Some(decode_name(value, None)),
            b"size" => notes.size = Some(std::str::from_utf8(value).ok()?.parse().ok()?),
            b"mtime" => notes.modified = std::str::from_utf8(value).ok().and_then(pax_time),
            _ if key.starts_with(b"GNU.sparse.") => notes.sparse = true,
            _ => {}
        }
    }
    Some(())
}

/// Seconds with any number of decimals. Times before 1970 are left out.
fn pax_time(text: &str) -> Option<SystemTime> {
    let (seconds, part) = text.split_once('.').unwrap_or((text, ""));
    let digits: String = part.chars().chain("000000000".chars()).take(9).collect();
    UNIX_EPOCH.checked_add(Duration::new(seconds.parse().ok()?, digits.parse().ok()?))
}

fn same_name(name: &str) -> String {
    let name = name.trim_start_matches("./");
    name.replace('\\', "/").to_lowercase()
}

/// Reads the headers of an archive of `len` bytes. `None` when the file is
/// no TAR archive, compressed or not.
pub(crate) fn read_index(
    file: File,
    len: u64,
    how: Compression,
    go_on: &mut GoOn,
    each: &mut Each,
) -> io::Result<Option<Files>> {
    let done = Arc::new(AtomicU64::new(0));
    let mut go_on = |percent: u8| go_on(percent);
    let mut stream = Stream {
        from: how.read(file, done.clone()),
        at: 0,
        done,
        len,
        go_on: &mut go_on,
        asked: 0,
    };
    let mut files = Files {
        list: Vec::new(),
        how,
    };
    let mut names: HashMap<String, u32> = HashMap::new();
    let mut notes = Notes::default();
    let mut first = true;
    loop {
        let mut block = [0; BLOCK];
        let filled = stream.fill(&mut block)?;
        if filled < BLOCK {
            // Some programs leave the empty blocks at the end out.
            if first || filled > 0 {
                return if first {
                    Ok(None)
                } else {
                    Err(damaged("it ends too early"))
                };
            }
            break;
        }
        if block == [0; BLOCK] {
            break;
        }
        if !is_header(&block) {
            if first {
                return Ok(None);
            }
            return Err(damaged("a header cannot be read"));
        }
        first = false;
        let wrong = || damaged("a header cannot be read");
        let stored = number(&block[124..136]).ok_or_else(wrong)?;
        match block[156] {
            b'x' | b'X' => {
                let bytes = stream.notes(stored)?;
                pax(&bytes, &mut notes).ok_or_else(wrong)?;
                continue;
            }
            // For all that follow: nothing in it matters here.
            b'g' => {
                stream.notes(stored)?;
                continue;
            }
            kind @ (b'L' | b'K') => {
                let bytes = stream.notes(stored)?;
                let name = Some(decode_name(text(&bytes), None));
                if kind == b'L' {
                    notes.name = name;
                } else {
                    notes.link = name;
                }
                continue;
            }
            _ => {}
        }
        let kind = block[156];
        let notes = std::mem::take(&mut notes);
        let name = notes.name.unwrap_or_else(|| {
            let mut name = text(&block[..100]).to_vec();
            let prefix = text(&block[345..500]);
            if &block[257..263] == b"ustar\0" && !prefix.is_empty() {
                name = [prefix, b"/", &name[..]].concat();
            }
            decode_name(&name, None)
        });
        let modified = notes
            .modified
            .or_else(|| UNIX_EPOCH.checked_add(Duration::from_secs(number(&block[136..148])?)));
        if kind == b'S' {
            // The map of a sparse file may go on after the header.
            let mut more = block[482] != 0;
            while more {
                let mut map = [0; BLOCK];
                if stream.fill(&mut map)? != BLOCK {
                    return Err(damaged("it ends too early"));
                }
                more = map[504] != 0;
            }
        }
        // Links have no data, whatever size some programs note.
        let is_link = matches!(kind, b'1' | b'2');
        let folder =
            kind == b'5' || kind == b'D' || matches!(kind, 0 | b'0') && name.ends_with('/');
        let data = if is_link {
            0
        } else {
            notes.size.unwrap_or(stored)
        };
        let mut slot = Slot {
            start: stream.at,
            size: data,
            plain: matches!(kind, 0 | b'0' | b'7') && !notes.sparse,
        };
        let mut attributes = Attributes::default();
        match kind {
            b'1' => {
                // Another name for a file that came before.
                let link = notes
                    .link
                    .unwrap_or_else(|| decode_name(text(&block[157..257]), None));
                match names.get(&same_name(&link)) {
                    Some(&order) => slot = files.list[order as usize],
                    None => slot.plain = false,
                }
            }
            b'2'..=b'4' | b'6' => {
                // Links, devices and pipes.
                attributes.reparse_point = true;
                slot.plain = false;
            }
            _ => {}
        }
        // The name of the volume, or the rest of a file from another one.
        if !matches!(kind, b'V' | b'M') {
            let order = files.list.len() as u32;
            if !folder {
                if files.list.len() >= MAX_FILES {
                    return Err(io::Error::other(
                        "The archive holds too many files to be opened.",
                    ));
                }
                files.list.push(slot);
                names.insert(same_name(&name), order);
            }
            each(Item {
                name,
                folder,
                size: slot.size,
                modified,
                attributes,
                order,
            })?;
        }
        let whole = data.checked_add(padding(data)).ok_or_else(wrong)?;
        stream.skip(whole)?;
    }
    if how != Compression::None {
        // Checks the rest, and the checksum at the end.
        let mut rest = vec![0; CHUNK];
        while stream.fill(&mut rest)? > 0 {}
    }
    Ok(Some(files))
}

/// The size of a single file that is compressed without a TAR around it,
/// which is only known at its end.
pub(crate) fn read_single(
    file: File,
    len: u64,
    how: Compression,
    go_on: &mut GoOn,
) -> io::Result<Files> {
    let done = Arc::new(AtomicU64::new(0));
    let mut from = how.read(file, done.clone());
    let mut piece = vec![0; CHUNK];
    let mut size = 0;
    loop {
        let count = from.read(&mut piece)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        let percent = done.load(Ordering::Relaxed).saturating_mul(100) / len.max(1);
        if !go_on(percent.min(100) as u8) {
            return Err(stopped());
        }
    }
    Ok(Files {
        list: vec![Slot {
            start: 0,
            size,
            plain: true,
        }],
        how,
    })
}

impl Files {
    pub fn first_size(&self) -> u64 {
        self.list.first().map_or(0, |slot| slot.size)
    }

    /// Where a file's contents are in the archive itself.
    pub fn place(&self, order: u32) -> Option<(u64, u64)> {
        let slot = self.list.get(order as usize)?;
        (self.how == Compression::None && slot.plain).then_some((slot.start, slot.size))
    }

    /// The checksums of all files, for which a compressed archive is read
    /// once from start to end. `None` for what is no plain file.
    pub fn checksums(&self, archive: &Path, each: &mut Sink) -> io::Result<Vec<Option<u32>>> {
        let mut orders: Vec<usize> = (0..self.list.len())
            .filter(|&order| self.list[order].plain)
            .collect();
        // Hard links have the place of an earlier file.
        orders.sort_by_key(|&order| (self.list[order].start, self.list[order].size));
        let mut found = vec![None; self.list.len()];
        let mut session = Session::default();
        let mut last = None;
        for order in orders {
            let slot = self.list[order];
            let place = (slot.start, slot.size);
            let crc = match last {
                Some((same, crc)) if same == place => crc,
                _ => {
                    let mut crc = 0;
                    self.unpack(archive, &mut session, order as u32, &mut |piece| {
                        crc = crc32(crc, piece);
                        each(piece)
                    })?;
                    crc
                }
            };
            last = Some((place, crc));
            found[order] = Some(crc);
        }
        Ok(found)
    }

    pub fn unpack(
        &self,
        archive: &Path,
        session: &mut Session,
        order: u32,
        each: &mut Sink,
    ) -> io::Result<()> {
        let slot = *self
            .list
            .get(order as usize)
            .filter(|slot| slot.plain)
            .ok_or_else(unsupported_kind)?;
        if slot.size == 0 {
            return Ok(());
        }
        if self.how == Compression::None {
            let mut file = File::open(archive)?;
            file.seek(SeekFrom::Start(slot.start))?;
            let mut left = slot.size;
            let mut piece = vec![0; CHUNK];
            while left > 0 {
                let count = left.min(CHUNK as u64) as usize;
                file.read_exact(&mut piece[..count])?;
                each(&piece[..count])?;
                left -= count as u64;
            }
            return Ok(());
        }
        let (mut run, at) = match session.run.take() {
            Some(run) if session.at <= slot.start => (run, session.at),
            _ => {
                let mut from = self.how.read(File::open(archive)?, Arc::default());
                (Run::start(None, move |p| p.send_all(&mut from))?, 0)
            }
        };
        let early = || damaged("it ends too early");
        if !run.skip(slot.start - at, each)? {
            return Err(early());
        }
        run.take(slot.size, each)?.ok_or_else(early)?;
        session.at = slot.start + slot.size;
        session.run = Some(run);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive::packed::tests::{Temp, tree, unpack_all};
    use crate::archive::zip::{Archive, crc32};
    use std::ops::ControlFlow;

    pub fn header(name: &str, kind: u8, size: u64) -> Vec<u8> {
        linked(name, kind, size, "")
    }

    fn linked(name: &str, kind: u8, size: u64, link: &str) -> Vec<u8> {
        let mut block = vec![0; BLOCK];
        block[..name.len()].copy_from_slice(name.as_bytes());
        block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
        block[136..148].copy_from_slice(b"00000000115\0");
        block[156] = kind;
        block[157..157 + link.len()].copy_from_slice(link.as_bytes());
        block[257..265].copy_from_slice(b"ustar\x0000");
        sum(&mut block);
        block
    }

    fn sum(block: &mut [u8]) {
        block[148..156].fill(b' ');
        let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
        block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    fn member(name: &str, kind: u8, data: &[u8]) -> Vec<u8> {
        let mut bytes = header(name, kind, data.len() as u64);
        bytes.extend(data);
        bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
        bytes
    }

    fn open(temp: &Temp, bytes: &[u8]) -> io::Result<Archive> {
        let path = temp.0.join("a.tar");
        std::fs::write(&path, bytes).unwrap();
        Archive::open(&path, |_| None)
    }

    fn names(archive: &Archive, inside: &str) -> String {
        let mut names = Vec::new();
        archive
            .list(Path::new(inside), &mut |e| {
                names.push(e.name().to_string_lossy().into_owned());
                ControlFlow::Continue(())
            })
            .unwrap();
        names.sort();
        names.join(" ")
    }

    #[test]
    fn all_kinds_of_entries_are_read() {
        let temp = Temp::new("tar");
        let long = format!("deep/{}/x.txt", "n".repeat(150));
        let mut binary = header("binary", b'0', 0);
        binary[124..136].copy_from_slice(&[0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3]);
        sum(&mut binary);
        binary.extend(b"bin");
        binary.resize(1024, 0);
        let mut prefix = member("p.txt", b'0', b"prefix");
        prefix[345..348].copy_from_slice(b"pre");
        sum(&mut prefix[..BLOCK]);
        let path = "28 path=pax/Gr\u{fc}\u{df}e.txt\n".replace("28", "24");
        let mut sparse = header("sparse", b'S', 3);
        sparse[482] = 1;
        sum(&mut sparse);
        sparse.resize(1024, 0);
        sparse.extend(b"map");
        sparse.resize(1536, 0);
        let mut bytes = [
            member("./", b'5', b""),
            member("./docs/", b'5', b""),
            member("./docs/one.txt", b'0', b"one"),
            linked("same.txt", b'1', 0, "./docs/one.txt"),
            linked("link", b'2', 0, "/etc/passwd"),
            linked("lost", b'1', 0, "none"),
            member("././@LongLink", b'L', format!("{long}\0").as_bytes()),
            member("short", b'0', b"long"),
            member("pax", b'x', path.as_bytes()),
            member("short", b'0', b"pax"),
            member("global", b'g', b"11 a=b1234\n"),
            binary,
            prefix,
            sparse,
            member("../evil", b'0', b"no"),
            member("/etc/evil", b'0', b"no"),
            member("old/", 0, b""),
        ]
        .concat();
        bytes.resize(bytes.len() + 1024, 0);
        let archive = open(&temp, &bytes).unwrap();
        assert_eq!(
            names(&archive, ""),
            "binary deep docs link lost old pax pre same.txt sparse"
        );
        assert_eq!(names(&archive, "pax"), "Gr\u{fc}\u{df}e.txt");
        assert_eq!(archive.unsafe_names, 2);
        let link = archive.entry(Path::new("link")).unwrap();
        assert!(link.attributes().reparse_point);
        let one = archive.entry(Path::new("docs/one.txt")).unwrap();
        assert_eq!(
            one.modified(),
            Some(UNIX_EPOCH + Duration::from_secs(0o115))
        );
        // "lost" and "sparse" cannot be unpacked, and the link is left out.
        use crate::jobs::job::Answer::Skip;
        let report = unpack_all(&temp, "", "a.tar", "out", &[Skip, Skip]);
        assert!(!report.is_clean());
        let (to, mut found) = (temp.0.join("out"), Vec::new());
        tree(&to, &to, &mut found);
        let sum = |text: &[u8]| crc32(1, text);
        let mut files: Vec<_> = found.into_iter().filter(|(_, sum)| *sum != 0).collect();
        files.sort_by_key(|(_, sum)| *sum);
        let mut expected = [
            ("binary", sum(b"bin")),
            (&long, sum(b"long")),
            ("docs/one.txt", sum(b"one")),
            ("pax/Gr\u{fc}\u{df}e.txt", sum(b"pax")),
            ("pre/p.txt", sum(b"prefix")),
            ("same.txt", sum(b"one")),
        ]
        .map(|(name, sum)| (name.replace('/', std::path::MAIN_SEPARATOR_STR), sum))
        .to_vec();
        expected.sort_by_key(|(_, sum)| *sum);
        assert_eq!(files, expected);
    }

    #[test]
    fn what_is_no_tar_or_damaged_says_so() {
        let temp = Temp::new("notar");
        let error = |bytes: &[u8]| open(&temp, bytes).unwrap_err().to_string();
        assert!(!error(&[b'x'; 2000]).contains("damaged"));
        assert!(error(&member("a", b'0', &[1; 600])[..900]).contains("damaged"));
        // More data than any file can have.
        let mut huge = header("huge", b'0', 0);
        huge[124..136].copy_from_slice(&[0x80, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255]);
        sum(&mut huge);
        assert!(error(&huge).contains("damaged"));
        let note = header("n", b'L', 1 << 30);
        assert!(error(&note).contains("too large"));
        let bad = member("p", b'x', b"99 path=x\n");
        assert!(error(&bad).contains("damaged"));
        assert_eq!(names(&open(&temp, &[0; 1024]).unwrap(), ""), "");
    }

    #[test]
    fn altered_headers_do_no_harm() {
        let temp = Temp::new("tarfuzz");
        let whole = [
            member("p", b'x', b"14 size=00003\n"),
            member("a", b'0', b"abc"),
            member("l", b'L', b"long\0"),
            member("b", b'S', b"abc"),
        ]
        .concat();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 1) as usize
        };
        for _ in 0..3000 {
            let mut bytes = whole.clone();
            for _ in 0..1 + next() % 3 {
                let block = next() % (bytes.len() / BLOCK) * BLOCK;
                bytes[block + next() % BLOCK] = next() as u8;
                sum(&mut bytes[block..block + BLOCK]);
            }
            let _ = open(&temp, &bytes);
        }
    }
}
