//! Reading ZIP archives: the index at the end of the file, and the contents
//! of single members on demand. Nothing here writes to the disk.
//!
//! An archive is untrusted input. Names that could lead out of the archive
//! are left out of the index and counted, sizes are checked against the
//! file before anything is read, and contents are never kept as a whole, so
//! a member that unpacks to terabytes costs time but no memory.
//!
//! Names are compared as Windows does, without regard to case. When several
//! members have one name the last one counts, as in other programs.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

use crate::archive::packed::{Files, GoOn, Item};
use crate::archive::rar;
use crate::archive::rar_key::Password;
use crate::archive::seven;
use crate::archive::tar;
use crate::archive::unzip::Compression;
use crate::jobs::plan::{Inside, NodeKind, Stamp, Step};
use crate::panel::entry::{Attributes, Entry, EntryKind};
use crate::source::Source;

/// Turns the time a clock on the wall shows (year, month, day, hour, minute,
/// second), which is what ZIP keeps, into a system time.
pub type LocalTime = fn([u16; 6]) -> Option<SystemTime>;

/// Files and folders in one archive; more are refused, to bound the memory.
const MAX_NODES: usize = 4_000_000;
/// Folders inside one another; deeper names are left out.
pub(crate) const MAX_DEPTH: usize = 256;
const CHUNK: usize = 64 * 1024;
/// Unpacked bytes between two places where reading can start again.
const SPACING: u64 = 1024 * 1024;
/// Such places kept per member, at about 43 KB each.
const MAX_MARKS: usize = 256;
/// Unpacked bytes kept for reading backward.
const MAX_SPAN: u64 = 32 * 1024 * 1024;

pub(crate) fn damaged(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("The archive is damaged: {what}."),
    )
}

/// How a member is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    method: u16,
    encrypted: bool,
    pub(crate) crc: u32,
    packed: u64,
    pub size: u64,
    /// Of the local header.
    offset: u64,
    modified: Option<SystemTime>,
    attributes: Attributes,
    /// Its number in an archive of another format, where most of the above
    /// means nothing.
    pub(crate) order: Option<u32>,
}

#[derive(Debug)]
struct Node {
    name: Box<str>,
    /// `None` for a file.
    children: Option<Vec<u32>>,
    /// `None` for a folder that only shows in the names of its contents.
    member: Option<Member>,
}

/// The index of an archive.
#[derive(Debug)]
pub struct Archive {
    path: PathBuf,
    stamp: Stamp,
    /// The first is the archive itself.
    nodes: Vec<Node>,
    /// By parent and lower-case name.
    index: HashMap<(u32, Box<str>), u32>,
    /// Members left out for their names.
    pub unsafe_names: usize,
    /// Members hidden by another one with the same name.
    pub duplicates: usize,
    /// For all formats but ZIP.
    pub(crate) packed: Option<Files>,
}

pub(crate) fn stamp_of(file: &File) -> io::Result<Stamp> {
    let metadata = file.metadata()?;
    Ok(Stamp {
        size: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from(u16_at(bytes, at)) | u32::from(u16_at(bytes, at + 2)) << 16
}

pub(crate) fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from(u32_at(bytes, at)) | u64::from(u32_at(bytes, at + 4)) << 32
}

pub(crate) fn read_at(file: &mut File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

/// Where the index is, from the record at the end of the file.
pub(crate) struct End {
    pub count: u64,
    pub start: u64,
    pub size: u64,
    /// Bytes in front of the archive (a self-extracting program), which the
    /// offsets do not count.
    pub before: u64,
    pub comment: Vec<u8>,
}

fn find_end(file: &mut File, len: u64) -> io::Result<End> {
    const RECORD: usize = 22;
    let not_zip = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "This is not a ZIP archive, or its end is missing.",
        )
    };
    // The record, and after it a comment of at most 64 KB.
    let tail_len = len.min(RECORD as u64 + 0xFFFF) as usize;
    let mut tail = vec![0; tail_len];
    let tail_start = len - tail_len as u64;
    read_at(file, tail_start, &mut tail)?;
    let ends = |at: usize| at + RECORD + usize::from(u16_at(&tail, at + 20));
    let mut records = (0..(tail_len + 1).saturating_sub(RECORD))
        .rev()
        .filter(|&at| tail[at..].starts_with(b"PK\x05\x06") && ends(at) <= tail_len);
    let last = records.next().ok_or_else(not_zip)?;
    // A comment may look like a record; the real one reaches to the end.
    let at = std::iter::once(last)
        .chain(records)
        .find(|&at| ends(at) == tail_len)
        .unwrap_or(last);
    let record = &tail[at..at + RECORD];
    let mut end_at = tail_start + at as u64;
    let mut disks = [u16_at(record, 4), u16_at(record, 6)].map(u32::from);
    let mut count = u64::from(u16_at(record, 10));
    let mut size = u64::from(u32_at(record, 12));
    let mut offset = u64::from(u32_at(record, 16));
    let full = count == 0xFFFF || size == 0xFFFF_FFFF || offset == 0xFFFF_FFFF;
    if full && end_at >= 20 {
        let mut locator = [0; 20];
        read_at(file, end_at - 20, &mut locator)?;
        if locator.starts_with(b"PK\x06\x07") {
            let mut large = [0; 56];
            let large_at = u64_at(&locator, 8);
            if large_at > len.saturating_sub(56) {
                return Err(damaged("its index is not where it should be"));
            }
            read_at(file, large_at, &mut large)?;
            if !large.starts_with(b"PK\x06\x06") {
                return Err(damaged("its index is not where it should be"));
            }
            end_at = large_at;
            disks = [u32_at(&large, 16), u32_at(&large, 20)];
            count = u64_at(&large, 32);
            size = u64_at(&large, 40);
            offset = u64_at(&large, 48);
        }
    }
    if disks != [0, 0] {
        return Err(io::Error::other(
            "This is one part of an archive in several files, which cannot be opened.",
        ));
    }
    let start = end_at
        .checked_sub(size)
        .ok_or_else(|| damaged("its index is too large"))?;
    let before = start
        .checked_sub(offset)
        .ok_or_else(|| damaged("its index is not where it should be"))?;
    Ok(End {
        count,
        start,
        size,
        before,
        comment: tail[at + RECORD..ends(at)].to_vec(),
    })
}

/// The upper half of code page 437, which names without a mark for UTF-8 use.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐\
└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// Many programs write UTF-8 without saying so; text that is valid UTF-8 by
/// chance is rare.
pub(crate) fn decode_name(bytes: &[u8], unicode: Option<&[u8]>) -> String {
    if let Some(text) = unicode.and_then(|b| std::str::from_utf8(b).ok()) {
        return text.to_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let upper: Vec<char> = CP437.chars().collect();
    let decode = |&b: &u8| match b {
        0..0x80 => char::from(b),
        _ => upper[usize::from(b - 0x80)],
    };
    bytes.iter().map(decode).collect()
}

/// The parts of a member's name, or `None` when it could mean a place
/// outside the archive: `..`, a drive, an absolute path, control characters.
fn safe_parts(name: &str) -> Option<Vec<&str>> {
    let name = name.strip_suffix(['/', '\\']).unwrap_or(name);
    let parts: Vec<&str> = name.split(['/', '\\']).collect();
    let safe = |part: &&str| {
        // Windows drops dots and spaces at the end: ". ." is "..".
        !part.trim_end_matches(['.', ' ']).is_empty()
            && !part.contains(|c: char| c == ':' || c.is_control())
    };
    // "./name" is common and harmless.
    let parts = match parts[..] {
        [".", ref rest @ ..] => rest.to_vec(),
        _ => parts,
    };
    (!parts.is_empty() && parts.len() <= MAX_DEPTH && parts.iter().all(safe)).then_some(parts)
}

struct Extra<'a> {
    member: &'a mut Member,
    name: Option<&'a [u8]>,
}

impl<'a> Extra<'a> {
    /// Reads the additional fields: 64-bit sizes, exact times and a Unicode
    /// name.
    fn read(&mut self, mut bytes: &'a [u8], raw_name: &[u8]) {
        while bytes.len() >= 4 {
            let (id, len) = (u16_at(bytes, 0), usize::from(u16_at(bytes, 2)));
            let Some(field) = bytes.get(4..4 + len) else {
                return;
            };
            bytes = &bytes[4 + len..];
            match id {
                1 => {
                    let m = &mut *self.member;
                    let wide = [&mut m.size, &mut m.packed, &mut m.offset];
                    let full = wide.into_iter().filter(|v| **v == 0xFFFF_FFFF);
                    for (value, eight) in full.zip(field.as_chunks::<8>().0) {
                        *value = u64_at(eight, 0);
                    }
                }
                0x5455 if len >= 5 && field[0] & 1 != 0 => {
                    let seconds = u32_at(field, 1) as i32;
                    let span = Duration::from_secs(u64::from(seconds.unsigned_abs()));
                    self.member.modified = if seconds < 0 {
                        UNIX_EPOCH.checked_sub(span)
                    } else {
                        UNIX_EPOCH.checked_add(span)
                    };
                }
                // Windows times: 100 ns steps since 1601.
                0x000A if len >= 16 && u16_at(field, 4) == 1 => {
                    let ticks = u64_at(field, 8);
                    if let Some(ticks) = ticks.checked_sub(116_444_736_000_000_000) {
                        let span = Duration::from_micros(ticks / 10)
                            + Duration::from_nanos(ticks % 10 * 100);
                        self.member.modified = UNIX_EPOCH.checked_add(span);
                    }
                }
                0x7075 if len > 5 && field[0] == 1 && u32_at(field, 1) == crc32(0, raw_name) => {
                    self.name = Some(&field[5..]);
                }
                _ => {}
            }
        }
    }
}

type EachEntry<'a> = dyn FnMut(&[u8; 46], &[u8], &End) -> io::Result<()> + 'a;

/// Gives `each` the entries of the index: the fixed part and what follows
/// it (name, additional fields, comment).
pub(crate) fn read_index(file: &mut File, len: u64, each: &mut EachEntry) -> io::Result<End> {
    let end = find_end(file, len)?;
    file.seek(SeekFrom::Start(end.start))?;
    let mut reader = BufReader::with_capacity(CHUNK, file).take(end.size);
    let cut_short = |_| damaged("its index ends too early");
    let mut count = 0;
    let mut text = Vec::new();
    while reader.limit() > 0 {
        let mut head = [0; 46];
        reader.read_exact(&mut head).map_err(cut_short)?;
        if !head.starts_with(b"PK\x01\x02") {
            // A signature may follow the last entry.
            if head.starts_with(b"PK\x05\x05") && count == end.count {
                break;
            }
            return Err(damaged("its index cannot be read"));
        }
        let len = [28, 30, 32].map(|at| usize::from(u16_at(&head, at)));
        text.resize(len.iter().sum(), 0);
        reader.read_exact(&mut text).map_err(cut_short)?;
        count += 1;
        each(&head, &text, &end)?;
    }
    // The count is kept in 16 bits, which some programs overflow.
    if count & 0xFFFF != end.count & 0xFFFF {
        return Err(damaged("its index is incomplete"));
    }
    Ok(end)
}

/// The name in an entry of the index, whether it is a folder, and the rest.
fn read_entry(head: &[u8; 46], text: &[u8], end: &End, local: LocalTime) -> (String, bool, Member) {
    let [name_len, extra_len] = [28, 30].map(|at| usize::from(u16_at(head, at)));
    let raw_name = &text[..name_len];
    let (time, date) = (u16_at(head, 12), u16_at(head, 14));
    let external = u32_at(head, 38);
    let unix_link = head[5] == 3 && external >> 28 == 0xA;
    let mut member = Member {
        method: u16_at(head, 10),
        encrypted: head[8] & 1 != 0,
        crc: u32_at(head, 16),
        packed: u64::from(u32_at(head, 20)),
        size: u64::from(u32_at(head, 24)),
        offset: u64::from(u32_at(head, 42)),
        modified: local([
            1980 + (date >> 9),
            date >> 5 & 15,
            date & 31,
            time >> 11,
            time >> 5 & 63,
            (time & 31) * 2,
        ]),
        attributes: Attributes {
            read_only: external & 1 != 0,
            hidden: external & 2 != 0,
            system: external & 4 != 0,
            reparse_point: unix_link,
            archive: external & 0x20 != 0,
        },
        order: None,
    };
    let mut extra = Extra {
        member: &mut member,
        name: None,
    };
    extra.read(&text[name_len..name_len + extra_len], raw_name);
    let name = decode_name(raw_name, extra.name);
    member.offset = member.offset.saturating_add(end.before);
    let is_folder = name.ends_with(['/', '\\']) || external & 0x10 != 0;
    (name, is_folder, member)
}

/// What a writer needs to know of an entry: its place in the file, and for
/// a file its name as [`key`] makes it.
pub(crate) fn place_and_key(head: &[u8; 46], text: &[u8], end: &End) -> (u64, Option<String>) {
    let (name, is_folder, member) = read_entry(head, text, end, |_| None);
    let mut key = safe_parts(&name).map(|parts| key(&parts));
    if is_folder && let Some(key) = &mut key {
        key.push('/');
    }
    (member.offset, key)
}

/// Size and checksum of a file in an archive, as far as known.
pub(crate) type Known = (u64, Option<u32>);

/// How names are compared. That of a folder gets a "/" at the end.
pub(crate) fn key(parts: &[&str]) -> String {
    parts.join("/").to_lowercase()
}

impl Archive {
    /// Reads the index of the archive at `path`.
    pub fn open(path: &Path, local: LocalTime) -> io::Result<Archive> {
        Self::open_slowly(path, local, None, &mut |_| true)
    }

    /// The same for one that may take long: a compressed TAR archive has to
    /// be unpacked to the end. `go_on` gets the percentage done.
    pub(crate) fn open_slowly(
        path: &Path,
        local: LocalTime,
        password: Option<&Password>,
        go_on: &mut GoOn,
    ) -> io::Result<Archive> {
        // "notes.txt.gz" holds "notes.txt"; a name with ".tar" says TAR.
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let inside = crate::archive::stem(&name);
        let single = inside.len() + 3 == name.len() && name.to_lowercase().ends_with(".gz");
        let single = single.then_some(Path::new(inside));
        Self::open_as(path, local, password, go_on, single)
    }

    /// Opens it whatever its name is; `single` is what to call a compressed
    /// file without a TAR.
    pub(crate) fn open_named(
        path: &Path,
        local: LocalTime,
        single: Option<&Path>,
    ) -> io::Result<Archive> {
        Self::open_as(path, local, None, &mut |_| true, single)
    }

    fn open_as(
        path: &Path,
        local: LocalTime,
        password: Option<&Password>,
        go_on: &mut GoOn,
        single: Option<&Path>,
    ) -> io::Result<Archive> {
        let mut file = File::open(path)?;
        let stamp = stamp_of(&file)?;
        let mut archive = Archive {
            path: path.to_path_buf(),
            stamp,
            nodes: vec![Node {
                name: "".into(),
                children: Some(Vec::new()),
                member: None,
            }],
            index: HashMap::new(),
            unsafe_names: 0,
            duplicates: 0,
            packed: None,
        };
        if archive.open_packed(&mut file, local, password, go_on, single)? {
            return Ok(archive);
        }
        read_index(&mut file, stamp.size, &mut |head, text, end| {
            let (name, is_folder, member) = read_entry(head, text, end, local);
            // "/" or "./" alone is the archive itself.
            if is_folder && matches!(name.as_str(), "/" | "./") {
                return Ok(());
            }
            match safe_parts(&name) {
                Some(parts) => archive.add(&parts, is_folder, member)?,
                None => archive.unsafe_names += 1,
            }
            Ok(())
        })?;
        Ok(archive)
    }

    /// Reads the index when the file has another format than ZIP.
    fn open_packed(
        &mut self,
        file: &mut File,
        local: LocalTime,
        password: Option<&Password>,
        go_on: &mut GoOn,
        single: Option<&Path>,
    ) -> io::Result<bool> {
        let mut start = [0; 8];
        if self.stamp.size < 8 {
            return Ok(false);
        }
        read_at(file, 0, &mut start)?;
        file.seek(SeekFrom::Start(0))?;
        let (own, len) = (file.try_clone()?, self.stamp.size);
        let how = Compression::of(&start);
        let mut each = |item: Item| {
            let member = Member {
                method: 0,
                encrypted: false,
                crc: 0,
                packed: 0,
                size: item.size,
                offset: 0,
                modified: item.modified,
                attributes: item.attributes,
                order: Some(item.order),
            };
            // "./" alone is the archive itself.
            if item.folder && matches!(item.name.as_str(), "." | "./") {
                return Ok(());
            }
            match safe_parts(&item.name) {
                Some(parts) => self.add(&parts, item.folder, member)?,
                None => self.unsafe_names += 1,
            }
            Ok(())
        };
        let files = if rar::is_rar(&start) {
            let files = rar::read_index(own, len, local, password, &mut each)?;
            self.duplicates += files.versions;
            Files::Rar(files)
        } else if seven::is_7z(&start) {
            Files::Seven(seven::read_index(own, &mut each)?)
        } else if start.starts_with(b"PK") {
            return Ok(false);
        } else {
            match tar::read_index(own, len, how, go_on, &mut each)? {
                Some(files) => Files::Tar(files),
                None if how == Compression::None => return Ok(false),
                None if single.is_some() => {
                    file.seek(SeekFrom::Start(0))?;
                    let files = tar::read_single(file.try_clone()?, len, how, go_on)?;
                    let seconds = u64::from(u32_at(&start, 4));
                    each(Item {
                        name: single
                            .unwrap_or(Path::new(""))
                            .to_string_lossy()
                            .into_owned(),
                        folder: false,
                        size: files.first_size(),
                        modified: (seconds > 0)
                            .then(|| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)),
                        attributes: Attributes::default(),
                        order: 0,
                    })?;
                    Files::Tar(files)
                }
                None => return Err(io::Error::other("This is not a TAR archive.")),
            }
        };
        self.packed = Some(files);
        Ok(true)
    }

    fn add(&mut self, parts: &[&str], is_folder: bool, member: Member) -> io::Result<()> {
        let mut at = 0;
        for (depth, part) in parts.iter().enumerate() {
            let last = depth + 1 == parts.len();
            let folder = !last || is_folder;
            let key = (at, part.to_lowercase().into_boxed_str());
            let found = self.index.get(&key).copied();
            let next = match found {
                Some(node) => {
                    if self.nodes[node as usize].children.is_some() != folder {
                        // A file and a folder with one name: the first stays.
                        self.duplicates += 1;
                        return Ok(());
                    }
                    node
                }
                None => {
                    if self.nodes.len() >= MAX_NODES {
                        return Err(io::Error::other(
                            "The archive holds too many files to be opened.",
                        ));
                    }
                    let node = self.nodes.len() as u32;
                    self.nodes.push(Node {
                        name: (*part).into(),
                        children: folder.then(Vec::new),
                        member: None,
                    });
                    self.index.insert(key, node);
                    if let Some(children) = &mut self.nodes[at as usize].children {
                        children.push(node);
                    }
                    node
                }
            };
            if last {
                let node = &mut self.nodes[next as usize];
                if node.member.replace(member).is_some() {
                    self.duplicates += 1;
                }
                if !folder {
                    node.name = (*part).into();
                }
            }
            at = next;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn stamp(&self) -> Stamp {
        self.stamp
    }

    /// What the user should know about names that are not listed.
    pub fn note(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.unsafe_names > 0 {
            parts.push(format!("{} with unsafe names", self.unsafe_names));
        }
        if self.duplicates > 0 {
            parts.push(format!("{} with a name used twice", self.duplicates));
        }
        (!parts.is_empty()).then(|| format!("NOT SHOWN: {}", parts.join(", ")))
    }

    fn find(&self, inside: &Path) -> Option<&Node> {
        let mut at = 0;
        for component in inside.components() {
            let Component::Normal(part) = component else {
                return None;
            };
            let key = (at, part.to_str()?.to_lowercase().into_boxed_str());
            at = *self.index.get(&key)?;
        }
        self.nodes.get(at as usize)
    }

    /// Lists folder `inside` the archive; empty for the archive itself.
    pub fn list(
        &self,
        inside: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        let children = match self.find(inside) {
            Some(Node {
                children: Some(children),
                ..
            }) => children,
            Some(_) => return Err(io::Error::other("this is a file in an archive")),
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "there is no such folder in the archive",
                ));
            }
        };
        for &child in children {
            if sink(entry(&self.nodes[child as usize])).is_break() {
                break;
            }
        }
        Ok(())
    }

    /// One file or folder in the archive.
    pub fn entry(&self, inside: &Path) -> Option<Entry> {
        self.find(inside).map(entry)
    }

    /// The step that deletes what is at `inside` in this archive, which is
    /// at `path`.
    pub(crate) fn deletion(&self, path: &Path, inside: &Path) -> Option<Step> {
        fn add(archive: &Archive, node: &Node, below: &Path, out: &mut Vec<Inside>) {
            for &child in node.children.iter().flatten() {
                let child = &archive.nodes[child as usize];
                let path = below.join(&*child.name);
                let entry = entry(child);
                out.push(Inside {
                    path: path.clone(),
                    kind: kind(&entry),
                    stamp: Stamp::of(&entry),
                });
                add(archive, child, &path, out);
            }
        }
        fn kind(entry: &Entry) -> NodeKind {
            if entry.is_dir() {
                NodeKind::Folder
            } else {
                NodeKind::File
            }
        }
        let node = self.find(inside).filter(|_| inside != Path::new(""))?;
        let mut contents = Vec::new();
        add(self, node, Path::new(""), &mut contents);
        let entry = entry(node);
        Some(Step::Recycle {
            target: path.join(inside),
            kind: kind(&entry),
            stamp: Stamp::of(&entry),
            inside: contents,
        })
    }

    /// Everything that has an entry of its own, by its key.
    pub(crate) fn everything(&self) -> BTreeMap<String, Known> {
        let mut out = BTreeMap::new();
        let mut open = vec![(0, String::new())];
        while let Some((at, above)) = open.pop() {
            let node = &self.nodes[at as usize];
            for &child in node.children.iter().flatten() {
                let node = &self.nodes[child as usize];
                let mut key = format!("{above}{}", node.name.to_lowercase());
                if node.children.is_some() {
                    key.push('/');
                    open.push((child, key.clone()));
                }
                if let Some(member) = &node.member {
                    let crc = match (&self.packed, &node.children) {
                        (_, Some(_)) => None,
                        (Some(_), None) => self.crc_of(member),
                        (None, None) => Some(member.crc),
                    };
                    let size = if node.children.is_some() {
                        0
                    } else {
                        member.size
                    };
                    out.insert(key, (size, crc));
                }
            }
        }
        out
    }

    /// The checksum the archive has for a file, when there is one.
    pub(crate) fn known_crc(&self, member: &Member) -> io::Result<Option<u32>> {
        if self.packed.is_some() {
            return Ok(self.crc_of(member));
        }
        // These may have none, and then it says 0.
        if member.encrypted || member.method == 99 {
            return Err(crate::archive::packed::encrypted());
        }
        Ok(Some(member.crc))
    }

    /// The checksum of a file in another format, when there is one.
    pub(crate) fn crc_of(&self, member: &Member) -> Option<u32> {
        self.packed.as_ref()?.crc(member.order?)
    }

    /// The file `inside`; `None` for a folder or when there is none.
    pub fn member(&self, inside: &Path) -> Option<Member> {
        self.find(inside)
            .filter(|node| node.children.is_none())?
            .member
    }
}

fn entry(node: &Node) -> Entry {
    let member = node.member.as_ref();
    let (kind, size) = match node.children {
        Some(_) => (EntryKind::Directory, 0),
        None => (EntryKind::File, member.map_or(0, |m| m.size)),
    };
    Entry::new(
        (&*node.name).into(),
        kind,
        size,
        member.and_then(|m| m.modified),
        member.map_or(Attributes::default(), |m| m.attributes),
    )
}

// ----- Contents ------------------------------------------------------------

/// A place in the packed data where unpacking can go on.
#[derive(Clone)]
struct Mark {
    output: u64,
    input: u64,
    state: Box<InflateState>,
}

/// A member that was unpacked once, and found to be complete and correct.
/// Any part of it can be read again without starting over.
pub struct Content {
    archive: PathBuf,
    stamp: Stamp,
    start: u64,
    packed: u64,
    size: u64,
    /// Empty for a member stored without compression.
    marks: Vec<Mark>,
    /// The contents themselves, where they cannot be read in parts.
    whole: Option<Vec<u8>>,
}

impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Content")
            .field("archive", &self.archive)
            .field("size", &self.size)
            .field("marks", &self.marks.len())
            .finish_non_exhaustive()
    }
}

pub(crate) fn open_unchanged(path: &Path, stamp: Stamp) -> io::Result<File> {
    let file = File::open(path)?;
    if stamp_of(&file)? == stamp {
        Ok(file)
    } else {
        Err(io::Error::other(
            "The archive has changed. Refresh the panel (Ctrl+R) and try again.",
        ))
    }
}

struct Unpacker {
    state: Box<InflateState>,
    /// Packed bytes used, and unpacked bytes made, so far.
    input: u64,
    output: u64,
    buffer: Vec<u8>,
    at: usize,
    ended: bool,
}

impl Unpacker {
    fn from(mark: Mark) -> Self {
        Self {
            state: mark.state,
            input: mark.input,
            output: mark.output,
            buffer: Vec::new(),
            at: 0,
            ended: false,
        }
    }

    fn mark(&self) -> Mark {
        Mark {
            output: self.output,
            input: self.input,
            state: self.state.clone(),
        }
    }

    /// Unpacks into `out`; 0 only at the end. `packed` bytes at `start` of
    /// `file` are the data.
    fn read(
        &mut self,
        file: &mut File,
        start: u64,
        packed: u64,
        out: &mut [u8],
    ) -> io::Result<usize> {
        while !self.ended && !out.is_empty() {
            let left = packed.saturating_sub(self.input);
            if self.at == self.buffer.len() && left > 0 {
                self.buffer.resize(left.min(CHUNK as u64) as usize, 0);
                self.at = 0;
                read_at(file, start + self.input, &mut self.buffer)?;
            }
            let given = &self.buffer[self.at..];
            let result = inflate(&mut self.state, given, out, MZFlush::None);
            self.at += result.bytes_consumed;
            self.input += result.bytes_consumed as u64;
            self.output += result.bytes_written as u64;
            match result.status {
                Ok(MZStatus::StreamEnd) => self.ended = true,
                Ok(_) | Err(MZError::Buf) => {
                    if result.bytes_consumed + result.bytes_written == 0 {
                        return Err(damaged("the data of this file ends too early"));
                    }
                }
                Err(_) => return Err(damaged("the data of this file cannot be unpacked")),
            }
            if result.bytes_written > 0 {
                return Ok(result.bytes_written);
            }
        }
        Ok(0)
    }
}

fn method_name(method: u16) -> String {
    match method {
        9 => "Deflate64".to_owned(),
        12 => "BZip2".to_owned(),
        14 => "LZMA".to_owned(),
        93 => "Zstandard".to_owned(),
        95 => "XZ".to_owned(),
        98 => "PPMd".to_owned(),
        other => format!("number {other}"),
    }
}

impl Content {
    /// Unpacks `member` once, keeping nothing of it, to check it and to
    /// prepare reading. Takes a while for a large one, so not for the UI
    /// thread. When cancelled the error is `Interrupted`.
    pub fn prepare(archive: &Archive, member: &Member, cancel: &AtomicBool) -> io::Result<Content> {
        Self::unpack(archive, member, true, &mut |_| {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."));
            }
            Ok(())
        })
    }

    /// Unpacks `member` from start to end, giving `each` the pieces. Only
    /// when this succeeds were all of them right.
    pub(crate) fn unpack(
        archive: &Archive,
        member: &Member,
        keep_marks: bool,
        each: &mut dyn FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<Content> {
        if member.encrypted || member.method == 99 {
            return Err(io::Error::other(
                "This file is protected with a password, which is not supported.",
            ));
        }
        if !matches!(member.method, 0 | 8) {
            return Err(io::Error::other(format!(
                "This file is packed with a method that is not supported ({}).",
                method_name(member.method)
            )));
        }
        let mut file = open_unchanged(&archive.path, archive.stamp)?;
        let mut head = [0; 30];
        read_at(&mut file, member.offset, &mut head)
            .map_err(|_| damaged("this file is not where it should be"))?;
        if !head.starts_with(b"PK\x03\x04") {
            return Err(damaged("this file is not where it should be"));
        }
        let start =
            member.offset + 30 + u64::from(u16_at(&head, 26)) + u64::from(u16_at(&head, 28));
        if start
            .checked_add(member.packed)
            .is_none_or(|end| end > archive.stamp.size)
        {
            return Err(damaged("the data of this file ends too early"));
        }
        let mut content = Content {
            archive: archive.path.clone(),
            stamp: archive.stamp,
            start,
            packed: member.packed,
            size: member.size,
            marks: Vec::new(),
            whole: None,
        };
        let mut out = vec![0; CHUNK];
        let mut crc = 0;
        let mut size = 0u64;
        let wrong_size = || damaged("the size of this file is not as recorded");
        if member.method == 0 {
            if member.packed != member.size {
                return Err(wrong_size());
            }
            while size < member.size {
                let count = (member.size - size).min(CHUNK as u64) as usize;
                read_at(&mut file, start + size, &mut out[..count])?;
                crc = crc32(crc, &out[..count]);
                size += count as u64;
                each(&out[..count])?;
            }
        } else {
            let mut spacing = SPACING;
            let mut unpacker = Unpacker::from(Mark {
                output: 0,
                input: 0,
                state: InflateState::new_boxed(DataFormat::Raw),
            });
            if keep_marks {
                content.marks.push(unpacker.mark());
            }
            loop {
                let count = unpacker.read(&mut file, start, member.packed, &mut out)?;
                if count == 0 {
                    break;
                }
                crc = crc32(crc, &out[..count]);
                size = unpacker.output;
                if size > member.size {
                    return Err(wrong_size());
                }
                each(&out[..count])?;
                let last = content.marks.last().map_or(0, |m| m.output);
                if keep_marks && size - last >= spacing && size < member.size {
                    content.marks.push(unpacker.mark());
                    if content.marks.len() > MAX_MARKS {
                        let mut index = 0;
                        content.marks.retain(|_| {
                            index += 1;
                            index % 2 == 1
                        });
                        spacing *= 2;
                    }
                }
            }
        }
        if size != member.size {
            return Err(wrong_size());
        }
        if crc != member.crc {
            return Err(damaged("the checksum of this file is wrong"));
        }
        Ok(content)
    }

    /// Contents that lie in the archive as they are.
    pub(crate) fn part(archive: &Archive, start: u64, size: u64) -> Content {
        Content {
            archive: archive.path.clone(),
            stamp: archive.stamp,
            start,
            packed: size,
            size,
            marks: Vec::new(),
            whole: None,
        }
    }

    /// Contents that are kept in memory.
    pub(crate) fn whole(archive: &Archive, bytes: Vec<u8>) -> Content {
        Content {
            archive: archive.path.clone(),
            stamp: archive.stamp,
            start: 0,
            packed: 0,
            size: bytes.len() as u64,
            marks: Vec::new(),
            whole: Some(bytes),
        }
    }

    /// Opens the member for reading. Fails when the archive has changed.
    pub fn open(self: &Arc<Self>) -> io::Result<ContentSource> {
        Ok(ContentSource {
            file: open_unchanged(&self.archive, self.stamp)?,
            content: self.clone(),
            unpacker: None,
            span: Vec::new(),
            span_start: 0,
        })
    }
}

/// Reads a prepared member at any place.
pub struct ContentSource {
    file: File,
    content: Arc<Content>,
    unpacker: Option<Unpacker>,
    /// Unpacked bytes around the last place read when going backward.
    span: Vec<u8>,
    span_start: u64,
}

impl std::fmt::Debug for ContentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentSource")
            .field("content", &self.content)
            .finish_non_exhaustive()
    }
}

impl ContentSource {
    /// Some bytes at `at`, which is before the end.
    fn piece(&mut self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let content = &*self.content;
        if let Some(bytes) = &content.whole {
            let have = &bytes[at as usize..];
            let count = have.len().min(buf.len());
            buf[..count].copy_from_slice(&have[..count]);
            return Ok(count);
        }
        if content.marks.is_empty() {
            read_at(&mut self.file, content.start + at, buf)?;
            return Ok(buf.len());
        }
        if let Some(have) = at
            .checked_sub(self.span_start)
            .and_then(|skip| self.span.get(usize::try_from(skip).ok()?..))
            .filter(|have| !have.is_empty())
        {
            let count = have.len().min(buf.len());
            buf[..count].copy_from_slice(&have[..count]);
            return Ok(count);
        }
        let next = content.marks.partition_point(|m| m.output <= at);
        let mark = &content.marks[next - 1];
        let now = self.unpacker.as_ref().map(|u| u.output);
        if now.is_none_or(|now| now > at || now < mark.output) {
            self.unpacker = Some(Unpacker::from(mark.clone()));
        }
        let Some(unpacker) = &mut self.unpacker else {
            return Ok(0);
        };
        let mut read = |unpacker: &mut Unpacker, out: &mut [u8]| {
            let count = unpacker.read(&mut self.file, content.start, content.packed, out)?;
            if count == 0 {
                return Err(damaged("the data of this file ends too early"));
            }
            Ok(count)
        };
        let end = content.marks.get(next).map_or(content.size, |m| m.output);
        if now.is_some_and(|now| now > at) && end - mark.output <= MAX_SPAN {
            self.span.resize((end - mark.output) as usize, 0);
            self.span_start = mark.output;
            let mut filled = 0;
            while filled < self.span.len() {
                match read(unpacker, &mut self.span[filled..]) {
                    Ok(count) => filled += count,
                    Err(error) => {
                        self.span.clear();
                        return Err(error);
                    }
                }
            }
            let have = &self.span[(at - mark.output) as usize..];
            let count = have.len().min(buf.len());
            buf[..count].copy_from_slice(&have[..count]);
            return Ok(count);
        }
        let mut skipped = [0; 16 * 1024];
        while unpacker.output < at {
            let count = (at - unpacker.output).min(skipped.len() as u64) as usize;
            read(unpacker, &mut skipped[..count])?;
        }
        read(unpacker, buf)
    }
}

impl Source for ContentSource {
    fn len(&self) -> u64 {
        self.content.size
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.content.size.saturating_sub(offset);
        let wanted = left.min(buf.len() as u64) as usize;
        let mut total = 0;
        while total < wanted {
            total += self.piece(offset + total as u64, &mut buf[total..wanted])?;
        }
        Ok(total)
    }
}

/// Tables for eight bytes at a time.
static CRC: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = value >> 1 ^ if value & 1 == 1 { 0xEDB8_8320 } else { 0 };
            bit += 1;
        }
        tables[0][i] = value;
        i += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut i = 0;
        while i < 256 {
            let before = tables[table - 1][i];
            tables[table][i] = before >> 8 ^ tables[0][(before & 0xFF) as usize];
            i += 1;
        }
        table += 1;
    }
    tables
};

/// The CRC-32 of ZIP, continued from `crc`; 0 to begin.
pub fn crc32(crc: u32, bytes: &[u8]) -> u32 {
    let mut crc = !crc;
    let (chunks, rest) = bytes.as_chunks::<8>();
    for eight in chunks {
        let mixed = u64_at(eight, 0) ^ u64::from(crc);
        crc = (0..8).fold(0, |sum, i| {
            sum ^ CRC[7 - i][(mixed >> (8 * i) & 0xFF) as usize]
        });
    }
    for &byte in rest {
        crc = crc >> 8 ^ CRC[0][((crc ^ u32::from(byte)) & 0xFF) as usize];
    }
    !crc
}

/// Makes archives for tests, also wrong ones.
#[cfg(test)]
pub(crate) mod build {
    use super::*;

    #[derive(Default)]
    pub struct Zip {
        pub bytes: Vec<u8>,
        pub index: Vec<u8>,
        pub count: u16,
    }

    pub struct Spec<'a> {
        pub name: &'a [u8],
        pub data: &'a [u8],
        pub method: u16,
        pub flags: u16,
        pub extra: &'a [u8],
        pub external: u32,
        pub host: u8,
    }

    pub fn spec<'a>(name: &'a str, data: &'a [u8]) -> Spec<'a> {
        Spec {
            name: name.as_bytes(),
            data,
            method: 8,
            flags: 0,
            extra: &[],
            external: 0,
            host: 0,
        }
    }

    impl Zip {
        pub fn add(&mut self, spec: &Spec) -> &mut Self {
            let packed = match spec.method {
                8 => miniz_oxide::deflate::compress_to_vec(spec.data, 6),
                _ => spec.data.to_vec(),
            };
            let offset = self.bytes.len() as u32;
            let mut common = Vec::new();
            for value in [spec.flags, spec.method, 0x6000, 0x5A21] {
                common.extend(value.to_le_bytes());
            }
            common.extend(crc32(0, spec.data).to_le_bytes());
            common.extend((packed.len() as u32).to_le_bytes());
            common.extend((spec.data.len() as u32).to_le_bytes());
            common.extend((spec.name.len() as u16).to_le_bytes());
            self.bytes.extend(b"PK\x03\x04\x14\0");
            self.bytes.extend(&common);
            self.bytes.extend([0, 0]);
            self.bytes.extend(spec.name);
            self.bytes.extend(&packed);
            self.index.extend(b"PK\x01\x02\x14");
            self.index.extend([spec.host, 20, 0]);
            self.index.extend(&common);
            self.index.extend((spec.extra.len() as u16).to_le_bytes());
            self.index.extend([0; 6]);
            self.index.extend(spec.external.to_le_bytes());
            self.index.extend(offset.to_le_bytes());
            self.index.extend(spec.name);
            self.index.extend(spec.extra);
            self.count += 1;
            self
        }

        pub fn finish(&self) -> Vec<u8> {
            let mut all = self.bytes.clone();
            all.extend(&self.index);
            all.extend(b"PK\x05\x06\0\0\0\0");
            all.extend(self.count.to_le_bytes());
            all.extend(self.count.to_le_bytes());
            all.extend((self.index.len() as u32).to_le_bytes());
            all.extend((self.bytes.len() as u32).to_le_bytes());
            all.extend([0, 0]);
            all
        }
    }
}

#[cfg(test)]
mod tests {
    use super::build::{Spec, Zip, spec};
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str, bytes: &[u8]) -> Temp {
            let path = crate::testing::temp_root()
                .join(format!("ferrum-zip-{name}-{}.zip", std::process::id()));
            std::fs::create_dir_all(crate::testing::temp_root()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            Temp(path)
        }

        fn open(&self) -> io::Result<Archive> {
            Archive::open(&self.0, |clock| {
                (clock == [2025, 1, 1, 12, 0, 0]).then_some(UNIX_EPOCH)
            })
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn list(archive: &Archive, inside: &str) -> String {
        let mut names = Vec::new();
        archive
            .list(Path::new(inside), &mut |e| {
                let name = e.name().to_string_lossy().into_owned();
                names.push(if e.is_dir() { name + "/" } else { name });
                ControlFlow::Continue(())
            })
            .unwrap();
        names.sort();
        names.join(" ")
    }

    fn content(archive: &Archive, inside: &str) -> io::Result<Vec<u8>> {
        let member = archive.member(Path::new(inside)).expect("member");
        let content = Content::prepare(archive, &member, &AtomicBool::new(false))?;
        let mut source = Arc::new(content).open()?;
        let mut all = vec![0; source.len() as usize];
        assert_eq!(source.read_at(0, &mut all)?, all.len());
        Ok(all)
    }

    /// Text that packs, but not to nothing.
    fn noise(len: usize) -> Vec<u8> {
        let mut x = 7u32;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                b'a' + (x >> 28) as u8
            })
            .collect()
    }

    #[test]
    fn lists_folders_and_reads_files() {
        let mut zip = Zip::default();
        zip.add(&spec("a.txt", b"alpha"))
            .add(&spec("dir/sub/b.txt", b"beta"))
            .add(&spec("dir/", b""))
            .add(&Spec {
                method: 0,
                ..spec("Dir/c.txt", b"stored")
            })
            .add(&spec("./d.txt", b""))
            .add(&spec("w\\in.txt", b"win"));
        let t = Temp::new("list", &zip.finish());
        let a = t.open().unwrap();
        assert_eq!(list(&a, ""), "a.txt d.txt dir/ w/");
        assert_eq!(list(&a, "DIR"), "c.txt sub/");
        assert_eq!(list(&a, "dir/sub"), "b.txt");
        assert_eq!(content(&a, "a.txt").unwrap(), b"alpha");
        assert_eq!(content(&a, "dir/c.txt").unwrap(), b"stored");
        assert_eq!(content(&a, "d.txt").unwrap(), b"");
        assert_eq!(content(&a, "w/in.txt").unwrap(), b"win");
        assert!(
            a.list(Path::new("a.txt"), &mut |_| ControlFlow::Continue(()))
                .is_err()
        );
        assert!(
            a.list(Path::new("no"), &mut |_| ControlFlow::Continue(()))
                .is_err()
        );
        assert!(a.member(Path::new("dir")).is_none());
        assert_eq!(a.note(), None);
        let entry = a.entry(Path::new("a.txt")).unwrap();
        assert_eq!((entry.size(), entry.modified()), (5, Some(UNIX_EPOCH)));
        // A program in front, and a comment that looks like an end.
        let mut bytes = b"MZ program".to_vec();
        bytes.extend(zip.finish());
        let len = bytes.len();
        let comment = [&b"PK\x05\x06"[..], &[0; 26]].concat();
        bytes[len - 2..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        bytes.extend(comment);
        let t = Temp::new("front", &bytes);
        let a = t.open().unwrap();
        assert_eq!(content(&a, "dir/sub/b.txt").unwrap(), b"beta");
        let t = Temp::new("empty", &Zip::default().finish());
        assert_eq!(list(&t.open().unwrap(), ""), "");
    }

    #[test]
    fn names_that_lead_outside_are_left_out() {
        let bad = [
            "../up",
            "a/../../up",
            "/abs",
            "\\\\srv\\share\\x",
            "C:/x",
            "c:x",
            "a//b",
            "a/.. /b",
            "...",
            "a:stream",
            "nul\0",
            "line\nbreak",
            " ",
            "",
            "..",
            "a/./b",
        ];
        let mut zip = Zip::default();
        for name in bad {
            zip.add(&spec(name, b"x"));
        }
        zip.add(&spec(&"d/".repeat(300), b""));
        zip.add(&spec("good", b"1"));
        let t = Temp::new("unsafe", &zip.finish());
        let a = t.open().unwrap();
        assert_eq!(list(&a, ""), "good");
        assert_eq!(a.unsafe_names, bad.len() + 1);
        assert!(a.note().unwrap().contains("17 with unsafe names"));
        assert!(a.member(Path::new("../good")).is_none());
    }

    #[test]
    fn the_last_of_several_with_one_name_counts() {
        let mut zip = Zip::default();
        zip.add(&spec("x", b"first"))
            .add(&spec("X", b"second"))
            .add(&spec("f", b"file"))
            .add(&spec("f/in", b"inside"));
        let t = Temp::new("twice", &zip.finish());
        let a = t.open().unwrap();
        assert_eq!(list(&a, ""), "X f");
        assert_eq!(content(&a, "x").unwrap(), b"second");
        assert_eq!(a.duplicates, 2);
    }

    #[test]
    fn names_times_and_attributes_are_understood() {
        assert_eq!(CP437.chars().count(), 128);
        let mut unicode = vec![1];
        unicode.extend(crc32(0, b"?.txt").to_le_bytes());
        unicode.extend("\u{65e5}.txt".as_bytes());
        let field = |id: u16, data: &[u8]| {
            let len = (data.len() as u16).to_le_bytes();
            [&id.to_le_bytes()[..], &len, data].concat()
        };
        let unicode = field(0x7075, &unicode);
        let unix = field(0x5455, &[1, 100, 0, 0, 0]);
        let ticks = 116_444_736_000_000_000u64 + 50_000_001;
        let ntfs = [
            &[0, 0, 0, 0, 1, 0, 24, 0][..],
            &ticks.to_le_bytes(),
            &[0; 16],
        ]
        .concat();
        let ntfs = field(0x000A, &ntfs);
        let mut zip = Zip::default();
        zip.add(&Spec {
            name: b"\x84\xe1.txt",
            ..spec("", b"")
        })
        .add(&spec("\u{416}.txt", b""))
        .add(&Spec {
            extra: &unicode,
            ..spec("?.txt", b"")
        })
        .add(&Spec {
            extra: &unix,
            external: 3,
            ..spec("unix", b"")
        })
        .add(&Spec {
            extra: &ntfs,
            ..spec("ntfs", b"")
        })
        .add(&Spec {
            external: 0xA1FF_0000,
            host: 3,
            ..spec("link", b"to")
        });
        let t = Temp::new("names", &zip.finish());
        let a = t.open().unwrap();
        assert_eq!(
            list(&a, ""),
            "link ntfs unix \u{e4}\u{df}.txt \u{416}.txt \u{65e5}.txt"
        );
        let get = |name: &str| a.entry(Path::new(name)).unwrap();
        assert_eq!(
            get("unix").modified(),
            Some(UNIX_EPOCH + Duration::from_secs(100))
        );
        assert!(get("unix").attributes().hidden && get("unix").attributes().read_only);
        assert_eq!(
            get("ntfs").modified(),
            Some(UNIX_EPOCH + Duration::from_nanos(5_000_000_100))
        );
        assert!(get("link").attributes().reparse_point);
    }

    #[test]
    fn large_archives_use_the_wide_fields() {
        let mut wide = Vec::new();
        for value in [5u64, 7, 0] {
            wide.extend(value.to_le_bytes());
        }
        let extra = [&[1, 0, 24, 0][..], &wide].concat();
        let mut zip = Zip::default();
        zip.add(&Spec {
            extra: &extra,
            ..spec("w", b"wide!")
        });
        zip.index[20..28].fill(0xFF);
        zip.index[42..46].fill(0xFF);
        let packed = (zip.bytes.len() - 31) as u64;
        let at = zip.index.len() - 16;
        zip.index[at..at + 8].copy_from_slice(&packed.to_le_bytes());
        let mut bytes = zip.bytes.clone();
        bytes.extend(&zip.index);
        let large_at = bytes.len() as u64;
        bytes.extend(b"PK\x06\x06");
        bytes.extend(44u64.to_le_bytes());
        bytes.extend([45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        for value in [1, 1, zip.index.len() as u64, zip.bytes.len() as u64] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(b"PK\x06\x07\0\0\0\0");
        bytes.extend(large_at.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(b"PK\x05\x06\0\0\0\0");
        bytes.extend([0xFF; 12]);
        bytes.extend([0, 0]);
        let t = Temp::new("wide", &bytes);
        assert_eq!(content(&t.open().unwrap(), "w").unwrap(), b"wide!");
    }

    #[test]
    fn damage_is_reported_and_never_panics() {
        let data = noise(3000);
        let mut zip = Zip::default();
        zip.add(&spec("a", &data)).add(&spec("b/c", b"short"));
        let good = zip.finish();
        let bytes_len = zip.bytes.len();
        let check = |bytes: &[u8]| -> bool {
            let t = Temp::new("damage", bytes);
            let Ok(a) = t.open() else { return false };
            let _ = list(&a, "");
            ["a", "b/c"].into_iter().all(|name| {
                a.member(Path::new(name)).is_some_and(|m| {
                    m.size < 1 << 20 && Content::prepare(&a, &m, &AtomicBool::new(false)).is_ok()
                })
            })
        };
        assert!(check(&good));
        for cut in (0..good.len()).step_by(37) {
            assert!(!check(&good[..cut]), "cut at {cut}");
        }
        for at in (31..bytes_len - 40).step_by(61) {
            let mut bad = good.clone();
            bad[at] ^= 0x55;
            assert!(!check(&bad), "changed at {at}");
        }
        // Anything in the index: an error or not, but no panic.
        for at in bytes_len..good.len() {
            for value in [0, 0xFF] {
                let mut bad = good.clone();
                bad[at] = value;
                let _ = check(&bad);
            }
        }
        assert!(!check(b"not an archive"));
        assert!(!check(b""));
    }

    #[test]
    fn what_cannot_be_unpacked_says_why() {
        let mut zip = Zip::default();
        zip.add(&Spec {
            flags: 1,
            ..spec("secret", b"x")
        })
        .add(&Spec {
            method: 14,
            ..spec("lzma", b"x")
        });
        let t = Temp::new("why", &zip.finish());
        let a = t.open().unwrap();
        assert!(
            content(&a, "secret")
                .unwrap_err()
                .to_string()
                .contains("password")
        );
        assert!(
            content(&a, "lzma")
                .unwrap_err()
                .to_string()
                .contains("LZMA")
        );
        // A changed archive is not read with the old index.
        std::fs::write(&t.0, b"something else").unwrap();
        assert!(content(&a, "secret").is_err());
        assert!(open_unchanged(&t.0, a.stamp()).is_err());
    }

    #[test]
    fn any_part_can_be_read_in_any_order() {
        let data = noise(5 * 1024 * 1024 + 123);
        let mut zip = Zip::default();
        zip.add(&spec("big", &data));
        let t = Temp::new("big", &zip.finish());
        let a = t.open().unwrap();
        let member = a.member(Path::new("big")).unwrap();
        let content = Arc::new(Content::prepare(&a, &member, &AtomicBool::new(false)).unwrap());
        assert_eq!(content.marks.len(), 5);
        let mut source = content.open().unwrap();
        let len = data.len();
        let mut check = |at: usize, count: usize| {
            let mut buf = vec![0; count];
            let got = source.read_at(at as u64, &mut buf).unwrap();
            assert_eq!(got, count.min(len.saturating_sub(at)), "{at}");
            assert!(buf[..got] == data[at.min(len)..at.min(len) + got], "{at}");
        };
        check(0, 100_000);
        check(len - 10, 100);
        check(len + 10, 100);
        for at in (0..len).step_by(300_000).rev() {
            check(at, 70_000);
        }
        for at in [4_000_000, 10, 2_097_152, 2_097_151, 3_500_000, 1, 0] {
            check(at, 1_200_000);
        }
        let stop = Content::prepare(&a, &member, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(stop.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn checksums_are_right() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(crc32(0, b"1234"), b"56789"), 0xCBF4_3926);
    }
}
