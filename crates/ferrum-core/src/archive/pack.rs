//! Putting files into ZIP archives, new or existing, and deleting from
//! archives. The other formats are written by `pack_new.rs`.
//!
//! An archive is never changed in place. The new one is written beside it
//! under a temporary name: first the new files, then everything the old one
//! has, as it is, without what was replaced. All new files are read back
//! and checked. Only then, and only if the old archive did not change
//! meanwhile, does the new one take its place. Until that moment stopping,
//! or any failure, leaves the old archive as it was.
//!
//! A file that cannot be read asks what to do, like in any other job.
//! Because the old archive is copied last, a file that is then skipped does
//! not take its older version out of the archive.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use miniz_oxide::deflate::core::CompressorOxide;
use miniz_oxide::deflate::stream::deflate;
use miniz_oxide::{DataFormat, MZFlush, MZStatus};

use crate::archive::Format;
use crate::archive::zip::{
    self, Archive, Content, Known, LocalTime, crc32, read_at, u16_at, u32_at,
};
use crate::jobs::job::{Answer, Failure, FileOps, Halt, Job, JobError, Losses, Options, Runner};
use crate::jobs::journal::{self, Journal, Record};
use crate::jobs::plan::{NodeKind, Stamp, Step, Steps, Totals};
use crate::panel::entry::Entry;
use crate::panel::loader::Waker;
use crate::tuning;

/// The opposite of [`LocalTime`]: what a clock on the wall shows.
pub type ClockTime = fn(SystemTime) -> Option<[u16; 6]>;

/// Of 0 to 9, for copies into an archive, and at first in the window for
/// packing. With ZIP it takes half as long as the usual 6, and the result was
/// 2% larger at most for the source text and the program measured.
pub const LEVEL: u8 = 4;
const CHUNK: usize = 64 * 1024;
const FULL: u32 = 0xFFFF_FFFF;
/// From this size on a file gets 64-bit sizes: data that cannot be
/// compressed grows a little.
const LARGE: u64 = 0xFFE0_0000;

/// The archive a job writes.
#[derive(Debug, Clone)]
pub struct Packing {
    pub archive: PathBuf,
    pub local: LocalTime,
    pub clock: ClockTime,
    /// Of 0, which only stores, to 9.
    pub level: u8,
    /// Deletes the files once the archive is complete and checked.
    pub remove_sources: bool,
    /// The program for RAR archives.
    pub rar: Option<PathBuf>,
}

/// Starts a job for steps whose targets are in the archive.
pub fn start(
    mut steps: Steps,
    ops: Arc<dyn FileOps>,
    packing: Packing,
    options: Options,
    record: Option<Record>,
    waker: Waker,
) -> io::Result<Job> {
    // What is there already has to be copied, too.
    let old = std::fs::metadata(&packing.archive).map_or(0, |m| m.len());
    steps.totals.bytes = steps.totals.bytes.saturating_add(old);
    let run = move |runner: Runner, steps: &[Step]| {
        let mut job = Packer {
            runner,
            packing,
            steps: steps.len(),
            skipped: HashSet::new(),
        };
        job.runner.journal =
            record.and_then(|r| Journal::create(&r, &job.runner.tag, steps.len()).ok());
        if let Some(journal) = &mut job.runner.journal {
            let _ = journal.begin_archive(&job.packing.archive);
        }
        let started = std::time::Instant::now();
        let format = Format::of(job.packing.archive.file_name().unwrap_or_default());
        match format {
            _ if steps.iter().any(|s| matches!(s, Step::Recycle { .. })) => {
                job.run_deletion(steps, format);
            }
            None | Some(Format::Zip) => job.run(steps),
            Some(format) => job.run_new(steps, format),
        }
        let mut report = job.runner.report;
        report.elapsed = started.elapsed();
        if let Some(journal) = job.runner.journal {
            journal.close();
        }
        report
    };
    Job::spawn(steps, ops, options, waker, run)
}

/// The archive as it was. It is opened only while it is read: an open file
/// could not be replaced.
struct Old {
    path: PathBuf,
    stamp: Stamp,
    index: Archive,
    /// Where the index starts, what offsets do not count, the comment.
    end: zip::End,
    /// Every entry's fixed and variable part.
    entries: Vec<OldEntry>,
}

struct OldEntry {
    bytes: Vec<u8>,
    offset: u64,
    key: Option<String>,
}

fn open_old(path: &Path, local: LocalTime) -> io::Result<Old> {
    let index = Archive::open(path, local)?;
    let mut file = zip::open_unchanged(path, index.stamp())?;
    let mut entries = Vec::new();
    let end = zip::read_index(&mut file, index.stamp().size, &mut |head, text, end| {
        let (offset, key) = zip::place_and_key(head, text, end);
        entries.push(OldEntry {
            bytes: [&head[..], text].concat(),
            offset,
            key,
        });
        Ok(())
    })?;
    if entries.iter().any(|e| e.offset >= end.start) {
        return Err(zip::damaged("a file is not where it should be"));
    }
    Ok(Old {
        stamp: index.stamp(),
        path: path.to_path_buf(),
        index,
        end,
        entries,
    })
}

impl Old {
    fn open(&self) -> io::Result<File> {
        zip::open_unchanged(&self.path, self.stamp)
    }
}

/// A new file, to be checked when the archive is complete.
struct Added {
    inside: PathBuf,
    crc: u32,
    size: u64,
}

/// The archive being written.
struct New {
    path: PathBuf,
    /// Closed when the archive is about to get its name.
    file: Option<File>,
    /// Where the next entry goes; whatever is after it does not count.
    at: u64,
    before: u64,
    index: Vec<u8>,
    count: u64,
    added: Vec<Added>,
    /// Old entries that go: new ones replace them, or they are deleted.
    dropped: HashSet<String>,
    compressor: Box<CompressorOxide>,
}

/// Bytes to put into a field of 32 bits, and whether they fit.
fn short(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(FULL)
}

fn field(id: u16, data: &[u8]) -> Vec<u8> {
    let len = data.len() as u16;
    [&id.to_le_bytes()[..], &len.to_le_bytes(), data].concat()
}

/// The additional fields in `bytes` other than those with `id`.
fn without(mut bytes: &[u8], id: u16) -> (Vec<u8>, Vec<u8>) {
    let (mut others, mut taken) = (Vec::new(), Vec::new());
    while bytes.len() >= 4 {
        let len = 4 + usize::from(u16_at(bytes, 2));
        if len > bytes.len() {
            break;
        }
        let (one, rest) = bytes.split_at(len);
        if u16_at(one, 0) == id {
            taken = one[4..].to_vec();
        } else {
            others.extend_from_slice(one);
        }
        bytes = rest;
    }
    others.extend_from_slice(bytes);
    (others, taken)
}

/// An old entry of the index for a file that is now at `offset`.
fn moved(entry: &[u8], offset: u64) -> io::Result<Vec<u8>> {
    let [name, extra] = [28, 30].map(|at| usize::from(u16_at(entry, at)));
    let (others, large) = without(&entry[46 + name..46 + name + extra], 1);
    // Unpacked and packed size, where they need 64 bits.
    let sizes = [24, 20]
        .iter()
        .filter(|&&at| u32_at(entry, at) == FULL)
        .count();
    let mut large = large.get(..sizes * 8).unwrap_or(&large).to_vec();
    if offset >= u64::from(FULL) {
        large.extend(offset.to_le_bytes());
    }
    let mut fields = Vec::new();
    if !large.is_empty() {
        fields = field(1, &large);
    }
    fields.extend(others);
    let Ok(len) = u16::try_from(fields.len()) else {
        return Err(io::Error::other(
            "An entry of the archive has no room for its new place.",
        ));
    };
    let mut head = entry[..46].to_vec();
    if offset >= u64::from(FULL) {
        let needs = u16_at(&head, 6).max(45);
        head[6..8].copy_from_slice(&needs.to_le_bytes());
    }
    head[30..32].copy_from_slice(&len.to_le_bytes());
    head[42..46].copy_from_slice(&short(offset).to_le_bytes());
    let (name, comment) = (&entry[46..46 + name], &entry[46 + name + extra..]);
    Ok([&head, name, &fields, comment].concat())
}

/// What the headers of a new entry say, but for its sizes.
struct Header {
    name: String,
    method: u16,
    /// Time and date as DOS keeps them.
    clock: [u16; 2],
    /// Seconds since 1970, in UTC.
    seconds: Option<i32>,
    attributes: u32,
    large: bool,
}

impl Header {
    fn new(name: String, entry: &Entry, size: u64, packing: &Packing) -> Self {
        let clock = packing.clock;
        let dos = entry
            .modified()
            .and_then(clock)
            .filter(|c| (1980..=2107).contains(&c[0]));
        let [year, month, day, hour, minute, second] = dos.unwrap_or([1980, 1, 1, 0, 0, 0]);
        let given = entry.attributes();
        let packed = Path::new(&name).extension().is_some_and(|e| {
            tuning::get()
                .lists
                .stored
                .iter()
                .any(|s| e.eq_ignore_ascii_case(s))
        });
        Self {
            method: if entry.is_dir() || size == 0 || packed || packing.level == 0 {
                0
            } else {
                8
            },
            clock: [
                (hour << 11) | (minute << 5) | (second / 2),
                ((year - 1980) << 9) | (month << 5) | day,
            ],
            seconds: entry
                .modified()
                .and_then(|t| Some(t.duration_since(UNIX_EPOCH).ok()?.as_secs()))
                .and_then(|s| i32::try_from(s).ok()),
            attributes: u32::from(given.read_only)
                | u32::from(given.hidden) << 1
                | u32::from(given.system) << 2
                | u32::from(entry.is_dir()) << 4,
            large: size >= LARGE,
            name,
        }
    }

    /// The part both headers have; `sizes` are packed and unpacked.
    fn common(&self, crc: u32, sizes: [u64; 2], extra: usize) -> Vec<u8> {
        let needs: u16 = if self.large { 45 } else { 20 };
        let utf8: u16 = if self.name.is_ascii() { 0 } else { 1 << 11 };
        let mut out = Vec::new();
        for value in [needs, utf8, self.method, self.clock[0], self.clock[1]] {
            out.extend(value.to_le_bytes());
        }
        out.extend(crc.to_le_bytes());
        for size in sizes {
            let size = if self.large { FULL } else { short(size) };
            out.extend(size.to_le_bytes());
        }
        out.extend((self.name.len() as u16).to_le_bytes());
        out.extend((extra as u16).to_le_bytes());
        out
    }

    fn time_field(&self) -> Vec<u8> {
        self.seconds.map_or(Vec::new(), |seconds| {
            field(0x5455, &[&[1][..], &seconds.to_le_bytes()].concat())
        })
    }

    /// In front of the data.
    fn local(&self, crc: u32, sizes: [u64; 2]) -> Vec<u8> {
        let mut extra = Vec::new();
        if self.large {
            let both = [sizes[1].to_le_bytes(), sizes[0].to_le_bytes()].concat();
            extra = field(1, &both);
        }
        extra.extend(self.time_field());
        let mut out = b"PK\x03\x04".to_vec();
        out.extend(self.common(crc, sizes, extra.len()));
        out.extend(self.name.as_bytes());
        out.extend(extra);
        out
    }

    /// In the index.
    fn entry(&self, crc: u32, sizes: [u64; 2], offset: u64) -> Vec<u8> {
        let mut large = Vec::new();
        if self.large {
            large.extend(sizes[1].to_le_bytes());
            large.extend(sizes[0].to_le_bytes());
        }
        if offset >= u64::from(FULL) {
            large.extend(offset.to_le_bytes());
        }
        let mut extra = Vec::new();
        if !large.is_empty() {
            extra = field(1, &large);
        }
        extra.extend(self.time_field());
        // Made by DOS, whose attributes these are.
        let mut out = b"PK\x01\x02\x2D\0".to_vec();
        out.extend(self.common(crc, sizes, extra.len()));
        out.extend([0; 6]);
        out.extend(self.attributes.to_le_bytes());
        out.extend(short(offset).to_le_bytes());
        out.extend(self.name.as_bytes());
        out.extend(extra);
        out
    }
}

/// Asked with the bytes dealt with so far; `false` stops.
type GoOn<'a> = &'a dyn Fn(u64) -> bool;

fn stopped() -> io::Error {
    io::Error::other("Stopped.")
}

fn copy_range(
    from: &mut File,
    mut at: u64,
    end: u64,
    to: &mut File,
    go_on: GoOn,
) -> io::Result<()> {
    let mut buffer = vec![0; (end - at).min(1 << 20) as usize];
    let start = at;
    while at < end {
        let count = (end - at).min(buffer.len() as u64) as usize;
        read_at(from, at, &mut buffer[..count])?;
        to.write_all(&buffer[..count])?;
        at += count as u64;
        if !go_on(at - start) {
            return Err(stopped());
        }
    }
    Ok(())
}

impl New {
    fn create(path: &Path, old: Option<&Old>, level: u8) -> io::Result<Self> {
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        let mut compressor = Box::new(CompressorOxide::default());
        compressor.set_format_and_level(DataFormat::Raw, level.clamp(1, 9));
        let (mut at, mut before) = (0, 0);
        if let Some(old) = old {
            // A program in front that unpacks the archive by itself.
            before = old.end.before;
            let first = old.entries.iter().map(|e| e.offset).min();
            at = first.unwrap_or(old.end.start);
            copy_range(&mut old.open()?, 0, at, &mut file, &|_| true)?;
        }
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
            at,
            before,
            index: Vec::new(),
            count: 0,
            added: Vec::new(),
            dropped: HashSet::new(),
            compressor,
        })
    }

    /// The file, cut off at `at` and ready to go on there.
    fn cut(&mut self) -> io::Result<File> {
        let mut file = match self.file.take() {
            Some(file) => file,
            None => File::options().read(true).write(true).open(&self.path)?,
        };
        let ready = file.set_len(self.at);
        let ready = ready.and_then(|()| file.seek(SeekFrom::Start(self.at)));
        // Kept in any case, so that a second try can use it.
        self.file = Some(file.try_clone()?);
        ready.map(|_| file)
    }

    /// Adds an entry; `source` is `None` for a folder. Fails without a
    /// trace: the next one is written over what this one left.
    fn add(
        &mut self,
        header: &Header,
        source: Option<(&mut dyn Read, u64)>,
        go_on: GoOn,
    ) -> Result<u32, Halt> {
        let mut file = self.cut()?;
        let head = header.local(0, [0, 0]);
        file.write_all(&head)?;
        let (mut crc, mut packed, mut size) = (0, 0u64, 0);
        if let Some((source, expected)) = source {
            size = expected;
            (crc, packed) = self.pack(&mut file, header.method, source, expected, go_on)?;
            file.seek(SeekFrom::Start(self.at))?;
            file.write_all(&header.local(crc, [packed, size]))?;
        }
        let offset = self.at - self.before;
        self.index.extend(header.entry(crc, [packed, size], offset));
        self.count += 1;
        self.at += head.len() as u64 + packed;
        Ok(crc)
    }

    /// Writes the data; returns its checksum and packed size.
    fn pack(
        &mut self,
        file: &mut File,
        method: u16,
        source: &mut dyn Read,
        expected: u64,
        go_on: GoOn,
    ) -> Result<(u32, u64), Halt> {
        let mut input = vec![0; CHUNK];
        let mut output = vec![0; CHUNK];
        let (mut crc, mut packed, mut size) = (0, 0, 0u64);
        self.compressor.reset();
        loop {
            let count = source.read(&mut input)?;
            size += count as u64;
            if size > expected || (count == 0 && size < expected) {
                return Err(JobError::SourceChanged.into());
            }
            let mut piece = &input[..count];
            crc = crc32(crc, piece);
            if method == 0 {
                file.write_all(piece)?;
                packed += count as u64;
            } else {
                let flush = if count == 0 {
                    MZFlush::Finish
                } else {
                    MZFlush::None
                };
                loop {
                    let done = deflate(&mut self.compressor, piece, &mut output, flush);
                    piece = &piece[done.bytes_consumed..];
                    file.write_all(&output[..done.bytes_written])?;
                    packed += done.bytes_written as u64;
                    match done.status {
                        Ok(MZStatus::StreamEnd) => break,
                        Ok(_) if count > 0 && piece.is_empty() && done.bytes_written < CHUNK => {
                            break;
                        }
                        Ok(_) => {}
                        // Nothing left to do for this piece.
                        Err(_) if count > 0 && piece.is_empty() => break,
                        Err(_) => return Err(io::Error::other("Packing failed.").into()),
                    }
                }
            }
            if !go_on(size) {
                return Err(Halt::Cancelled);
            }
            if count == 0 {
                return Ok((crc, packed));
            }
        }
    }

    /// Appends what stays of the old archive, and the index.
    fn complete(&mut self, old: Option<&Old>, go_on: GoOn) -> io::Result<()> {
        let mut file = self.cut()?;
        let mut index = Vec::new();
        let (mut at, mut count) = (self.at, self.count);
        let mut comment: &[u8] = &[];
        if let Some(old) = old {
            let stays = |entry: &OldEntry| {
                entry
                    .key
                    .as_ref()
                    .is_none_or(|key| !self.dropped.contains(key))
            };
            let mut from_file = old.open()?;
            // By place: a file reaches to the next one, or to the index.
            let mut places: BTreeMap<u64, bool> = BTreeMap::new();
            for entry in &old.entries {
                *places.entry(entry.offset).or_default() |= stays(entry);
            }
            let starts: Vec<(u64, bool)> = places.into_iter().collect();
            let mut now: BTreeMap<u64, u64> = BTreeMap::new();
            let mut done = 0;
            let mut next = 0;
            while let Some(&(from, keep)) = starts.get(next) {
                let mut end = next + 1;
                while starts.get(end).is_some_and(|(_, k)| *k == keep) {
                    end += 1;
                }
                let to = starts.get(end).map_or(old.end.start, |(start, _)| *start);
                if keep {
                    for (start, _) in &starts[next..end] {
                        now.insert(*start, at + start - from);
                    }
                    let so_far = |bytes| go_on(done + bytes);
                    copy_range(&mut from_file, from, to, &mut file, &so_far)?;
                    at += to - from;
                }
                done += to - from;
                next = end;
            }
            for entry in old.entries.iter().filter(|e| stays(e)) {
                let place = now.get(&entry.offset).copied().unwrap_or_default();
                index.extend(moved(&entry.bytes, place - self.before)?);
                count += 1;
            }
            comment = &old.end.comment;
        }
        index.extend_from_slice(&self.index);
        file.write_all(&index)?;
        let (size, offset) = (index.len() as u64, at - self.before);
        let mut end = Vec::new();
        let full = u64::from(FULL);
        if count >= 0xFFFF || size >= full || offset >= full {
            end.extend(b"PK\x06\x06");
            end.extend(44u64.to_le_bytes());
            end.extend([45, 0, 45, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            for value in [count, count, size, offset] {
                end.extend(value.to_le_bytes());
            }
            end.extend(b"PK\x06\x07\0\0\0\0");
            end.extend((at + size).to_le_bytes());
            end.extend(1u32.to_le_bytes());
        }
        end.extend(b"PK\x05\x06\0\0\0\0");
        let short_count = u16::try_from(count).unwrap_or(0xFFFF);
        end.extend(short_count.to_le_bytes());
        end.extend(short_count.to_le_bytes());
        end.extend(short(size).to_le_bytes());
        end.extend(short(offset).to_le_bytes());
        end.extend((comment.len() as u16).to_le_bytes());
        end.extend(comment);
        file.write_all(&end)?;
        file.sync_all()?;
        self.file = None;
        Ok(())
    }

    /// Reads the finished archive at `path` as anyone would.
    fn check(&self, local: LocalTime, go_on: GoOn) -> io::Result<()> {
        let wrong = || io::Error::other("The new archive is not as it should be.");
        let archive = Archive::open(&self.path, local)?;
        for added in &self.added {
            let member = archive.member(&added.inside).ok_or_else(wrong)?;
            if (member.crc, member.size) != (added.crc, added.size) {
                return Err(wrong());
            }
            Content::unpack(&archive, &member, false, &mut |_| {
                if go_on(0) { Ok(()) } else { Err(stopped()) }
            })?;
        }
        // The old ones came over unread; at least each is in its place.
        let len = archive.stamp().size;
        let mut file = File::open(&self.path)?;
        let mut places = Vec::new();
        zip::read_index(&mut file, len, &mut |head, text, end| {
            places.push(zip::place_and_key(head, text, end).0);
            Ok(())
        })?;
        for place in places {
            let mut start = [0; 4];
            read_at(&mut file, place, &mut start)?;
            if start != *b"PK\x03\x04" {
                return Err(wrong());
            }
        }
        Ok(())
    }
}

pub(crate) struct Packer<'a> {
    pub runner: Runner<'a>,
    pub packing: Packing,
    steps: usize,
    /// Steps whose files did not go in.
    skipped: HashSet<usize>,
}

impl Packer<'_> {
    /// Nothing comes of it: the old archive stays.
    pub(crate) fn give_up(&mut self, cancelled: bool) {
        let report = &mut self.runner.report;
        report.done = Totals::default();
        report.lost.clear();
        report.cancelled |= cancelled;
        report.not_run = if cancelled { self.steps } else { 0 };
    }

    /// Asks about a failure that concerns the archive as a whole. `false`:
    /// give up.
    pub(crate) fn again(&mut self, error: Halt) -> bool {
        let error = match error {
            Halt::Failed(error) if !self.runner.shared.cancelled() => error,
            _ => {
                self.give_up(true);
                return false;
            }
        };
        let failure = Failure {
            source: None,
            target: self.packing.archive.clone(),
            error,
        };
        if self.runner.ask(&failure) == Answer::Retry {
            return true;
        }
        self.give_up(false);
        self.runner.report.failed.push(failure);
        false
    }

    fn run(&mut self, steps: &[Step]) {
        let path = self.packing.archive.clone();
        let old = loop {
            let opened = match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
                Ok(_) => open_old(&path, self.packing.local).map(Some),
            };
            match opened {
                Ok(old) => break old,
                Err(error) => {
                    if !self.again(error.into()) {
                        return;
                    }
                }
            }
        };
        let staged = self.staged(0);
        let mut new = loop {
            match New::create(&staged, old.as_ref(), self.packing.level) {
                Ok(new) => break new,
                Err(error) => {
                    // A name this unique is ours.
                    let _ = std::fs::remove_file(&staged);
                    if !self.again(error.into()) {
                        return;
                    }
                }
            }
        };
        let mut placed = false;
        if self.fill(steps, old.as_ref(), &mut new) && new.count > 0 {
            while !placed {
                match self.finish(&staged, old.as_ref(), &mut new) {
                    Ok(losses) => {
                        placed = true;
                        if !losses.is_empty() {
                            self.runner.report.lost.push((path.clone(), losses));
                        }
                    }
                    Err(error) => {
                        if !self.again(error) {
                            break;
                        }
                    }
                }
            }
        }
        drop(new);
        if placed {
            let skipped = std::mem::take(&mut self.skipped);
            self.remove_sources(steps, &skipped);
        }
        if !placed && self.runner.ops.remove_file(&staged).is_err() && staged.exists() {
            self.runner.report.leftovers.push(staged);
        }
    }

    /// Adds the new files; `false` when stopped.
    fn fill(&mut self, steps: &[Step], old: Option<&Old>, new: &mut New) -> bool {
        let (mut bytes, mut items) = (0u64, 0);
        for (index, step) in steps.iter().enumerate() {
            let (current, target, size) = step.paths();
            {
                let mut state = self.runner.shared.lock();
                state.progress.steps = index;
                state.progress.items = items;
                state.progress.bytes = bytes;
                state.progress.current = current.to_path_buf();
                state.progress.target = target.to_path_buf();
                state.progress.current_bytes = 0;
                state.progress.current_size = size;
            }
            if self.runner.shared.cancelled() || !self.step(index, step, old, new) {
                self.give_up(true);
                return false;
            }
            bytes = bytes.saturating_add(size);
            items += step.items();
        }
        let mut state = self.runner.shared.lock();
        state.progress.steps = steps.len();
        state.progress.items = items;
        state.progress.bytes = bytes;
        state.progress.current_bytes = 0;
        state.progress.current = self.packing.archive.clone();
        true
    }

    /// Runs a step until it is done or skipped; `false` to stop.
    fn step(&mut self, index: usize, step: &Step, old: Option<&Old>, new: &mut New) -> bool {
        if self.runner.blocked(step) {
            self.runner.report.not_run += 1;
            self.runner.unmade(step);
            self.skipped.insert(index);
            return true;
        }
        loop {
            let error = match self.execute(step, old, new) {
                Ok(()) => return true,
                Err(Halt::Cancelled) => return false,
                Err(Halt::Failed(error)) => error,
            };
            let (source, target) = match step {
                Step::CopyFile { source, target, .. } => (Some(source.clone()), target.clone()),
                Step::MakeFolder { source, target } => (source.clone(), target.clone()),
                _ => (None, self.packing.archive.clone()),
            };
            let failure = Failure {
                source,
                target,
                error,
            };
            match self.runner.ask(&failure) {
                Answer::Retry => {}
                Answer::Stop => return false,
                Answer::Skip | Answer::SkipAll => {
                    self.runner.report.failed.push(failure);
                    self.runner.unmade(step);
                    self.skipped.insert(index);
                    return true;
                }
            }
        }
    }

    fn execute(&mut self, step: &Step, old: Option<&Old>, new: &mut New) -> Result<(), Halt> {
        match step {
            // The names of what goes into it imply a missing folder.
            // Moved folders are removed at the end.
            Step::MakeFolder { source: None, .. }
            | Step::FinishFolder { .. }
            | Step::RemoveFolder { .. } => Ok(()),
            Step::MakeFolder {
                source: Some(source),
                target,
            } => {
                let (inside, name) = self.name(target)?;
                if old.is_some_and(|old| old.index.entry(&inside).is_some()) {
                    return Err(JobError::TargetExists.into());
                }
                let entry = self.source_entry(source)?;
                let header = Header::new(format!("{name}/"), &entry, 0, &self.packing);
                new.add(&header, None, &|_| true)?;
                self.runner.report.done.folders += 1;
                Ok(())
            }
            Step::CopyFile {
                source,
                target,
                stamp,
                replace,
                ..
            } => {
                let (inside, name) = self.name(target)?;
                let there = old.and_then(|old| old.index.entry(&inside));
                match (there.as_ref().map(Stamp::of), replace) {
                    (Some(_), None) => return Err(JobError::TargetExists.into()),
                    (Some(now), Some(then)) if now != *then => {
                        return Err(JobError::TargetChanged.into());
                    }
                    _ => {}
                }
                let before = self.runner.check_source(source, *stamp)?;
                let entry = self.source_entry(source)?;
                let mut file = File::open(source)?;
                let header = Header::new(name, &entry, before.size, &self.packing);
                let shared = self.runner.shared;
                let go_on = |done| {
                    shared.lock().progress.current_bytes = done;
                    !shared.cancelled()
                };
                // Undone below when the file turns out to have changed.
                let was = (new.at, new.index.len(), new.count);
                let crc = new.add(&header, Some((&mut file, before.size)), &go_on)?;
                match self.runner.check_source(source, *stamp) {
                    Ok(after) if after == before => {}
                    other => {
                        (new.at, new.count) = (was.0, was.2);
                        new.index.truncate(was.1);
                        return Err(other.err().unwrap_or(JobError::SourceChanged).into());
                    }
                }
                if replace.is_some() {
                    let parts: Vec<_> = inside.iter().filter_map(|p| p.to_str()).collect();
                    new.dropped.insert(zip::key(&parts));
                }
                new.added.push(Added {
                    inside,
                    crc,
                    size: before.size,
                });
                self.runner.report.done.files += 1;
                self.runner.report.done.bytes += before.size;
                Ok(())
            }
            _ => Err(io::Error::from(io::ErrorKind::Unsupported).into()),
        }
    }

    /// The place in the archive, and its name as ZIP writes it.
    pub(crate) fn name(&self, target: &Path) -> Result<(PathBuf, String), JobError> {
        let inside = target
            .strip_prefix(&self.packing.archive)
            .map_err(|_| JobError::from(io::Error::from(io::ErrorKind::InvalidInput)))?;
        let parts: Option<Vec<&str>> = inside.iter().map(|part| part.to_str()).collect();
        let name = parts.as_ref().map(|p| p.join("/")).unwrap_or_default();
        let depth = parts.map_or(0, |p| p.len());
        // One more for the "/" of a folder.
        if depth == 0 || depth > zip::MAX_DEPTH || name.len() >= 0xFFFF {
            return Err(io::Error::other("The name is too long for an archive.").into());
        }
        Ok((inside.to_path_buf(), name))
    }

    pub(crate) fn source_entry(&self, source: &Path) -> Result<Entry, JobError> {
        let (Some(dir), Some(name)) = (source.parent(), source.file_name()) else {
            return Err(JobError::SourceGone);
        };
        self.runner.ops.stat(dir, name)?.ok_or(JobError::SourceGone)
    }

    /// Completes and checks the archive and puts it in place.
    fn finish(
        &mut self,
        staged: &Path,
        old: Option<&Old>,
        new: &mut New,
    ) -> Result<Vec<String>, Halt> {
        let shared = self.runner.shared;
        let copied = |done| {
            shared.lock().progress.current_bytes = done;
            !shared.cancelled()
        };
        new.complete(old, &copied)?;
        shared.lock().progress.current = PathBuf::from("Checking the archive");
        new.check(self.packing.local, &|_| !shared.cancelled())?;
        self.place(staged, old.map(|old| old.stamp))
    }

    /// Gives the finished archive its name, in place of the `old` one if
    /// there was one. Returns what could not be kept of that.
    pub(crate) fn place(&self, staged: &Path, old: Option<Stamp>) -> Result<Vec<String>, Halt> {
        let path = &self.packing.archive;
        let mut losses = Losses::default();
        if let Some(stamp) = old {
            losses = self.runner.ops.take_after(path, staged)?;
            // As late as possible.
            zip::open_unchanged(path, stamp).map_err(|_| JobError::TargetChanged)?;
        }
        if self.runner.shared.cancelled() {
            return Err(Halt::Cancelled);
        }
        let renamed = self.runner.ops.rename(staged, path, old.is_some());
        renamed.map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => JobError::TargetExists,
            _ => error.into(),
        })?;
        Ok(losses.data.into_iter().chain(losses.details).collect())
    }

    /// Deletes files and folders from the archive.
    fn run_deletion(&mut self, steps: &[Step], format: Option<Format>) {
        let staged = self.staged(0);
        loop {
            match self.delete(steps, format, &staged) {
                Ok((done, lost)) => {
                    self.runner.report.done.recycled = done;
                    if !lost.is_empty() {
                        let path = self.packing.archive.clone();
                        self.runner.report.lost.push((path, lost));
                    }
                    return;
                }
                Err(error) => {
                    // A name this unique is ours.
                    if self.runner.ops.remove_file(&staged).is_err() && staged.exists() {
                        self.runner.report.leftovers.push(staged);
                        self.give_up(true);
                        return;
                    }
                    if !self.again(error) {
                        return;
                    }
                }
            }
        }
    }

    /// Writes the archive without them, checks it and puts it in place.
    fn delete(
        &self,
        steps: &[Step],
        format: Option<Format>,
        staged: &Path,
    ) -> Result<(u64, Vec<String>), Halt> {
        let path = &self.packing.archive;
        let local = self.packing.local;
        let shared = self.runner.shared;
        let zip = match format {
            Some(Format::Zip) => Some(open_old(path, local)?),
            Some(Format::Rar) => None,
            _ => {
                return Err(io::Error::other(
                    "Files can only be deleted from ZIP and RAR archives.",
                )
                .into());
            }
        };
        let own;
        let old = match &zip {
            Some(old) => &old.index,
            None => {
                own = Archive::open(path, local)?;
                &own
            }
        };
        let (mut dropped, mut names, mut count) = (HashSet::new(), Vec::new(), 0);
        for step in steps {
            let Step::Recycle {
                target,
                kind,
                inside,
                ..
            } = step
            else {
                return Err(io::Error::from(io::ErrorKind::Unsupported).into());
            };
            let (place, _) = self.name(target)?;
            // Only what the user agreed to.
            if old.deletion(path, &place).as_ref() != Some(step) {
                return Err(io::Error::other("The archive changed meanwhile.").into());
            }
            let below = inside.iter().map(|i| (place.join(&i.path), i.kind));
            for (place, kind) in std::iter::once((place.clone(), *kind)).chain(below) {
                let parts: Vec<_> = place.iter().filter_map(|p| p.to_str()).collect();
                let end = if kind == NodeKind::Folder { "/" } else { "" };
                dropped.insert(zip::key(&parts) + end);
                names.push(parts.join("\\"));
            }
            count += step.items();
        }
        let mut stays = old.everything();
        stays.retain(|key, _| !dropped.contains(key));
        if let Some(old) = &zip {
            let mut new = New::create(staged, Some(old), self.packing.level)?;
            new.dropped = dropped;
            let copied = |done| {
                shared.lock().progress.bytes = done;
                !shared.cancelled()
            };
            new.complete(Some(old), &copied)?;
            shared.lock().progress.current = PathBuf::from("Checking the archive");
            new.check(local, &|_| !shared.cancelled())?;
        } else {
            if stays.is_empty() {
                return Err(io::Error::other(
                    "A RAR archive cannot be empty. Delete the archive itself instead.",
                )
                .into());
            }
            self.delete_from_rar(old, &names, staged)?;
        }
        same_as(&stays, &Archive::open(staged, local)?.everything())?;
        Ok((count, self.place(staged, Some(old.stamp()))?))
    }

    /// A temporary name beside the archive.
    pub(crate) fn staged(&self, index: usize) -> PathBuf {
        let name = journal::staged_name(&self.runner.tag, index);
        self.packing.archive.with_file_name(name)
    }
}

/// Whether an archive holds what it should, as far as the index tells.
pub(crate) fn same_as(
    wanted: &BTreeMap<String, Known>,
    found: &BTreeMap<String, Known>,
) -> io::Result<()> {
    let same = wanted.len() == found.len()
        && wanted.iter().zip(found).all(|((key, a), (other, b))| {
            // A checksum can be unknown in one of them.
            let sums = a.1.zip(b.1).is_none_or(|(a, b)| a == b);
            key == other && a.0 == b.0 && sums
        });
    if same {
        Ok(())
    } else {
        Err(io::Error::other("The new archive is not as it should be."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::zip::build::{Zip, spec};
    use crate::archive::{Archives, Extracting};
    use crate::jobs::job::Report;
    use crate::jobs::job::tests::{Ops, ops};
    use crate::jobs::plan::{
        Choice, Destination, Links, Operation, Plan, Planner, Reason, Request, Unpack,
    };
    use crate::panel::loader::{Enumerator, StdEnumerator};
    use std::ffi::OsString;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    const TIME: u64 = 1_700_000_000;

    struct Place(PathBuf, std::cell::Cell<bool>);

    /// With the WinRAR of the tests, if one is set.
    fn archives() -> Archives {
        let archives = Archives::new(Arc::new(StdEnumerator), |_| None);
        let folder = std::env::var("FERRUM_WINRAR").unwrap_or_default();
        archives.set_rar(&folder, &folder);
        archives
    }

    impl Place {
        fn new(name: &str) -> Self {
            let root = crate::testing::temp_root()
                .join(format!("ferrum-pack-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("src")).unwrap();
            Self(root, Default::default())
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }

        fn file(&self, path: &str, data: impl AsRef<[u8]>) {
            let path = self.at(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, data).unwrap();
            let time = UNIX_EPOCH + Duration::from_secs(TIME);
            let file = File::options().write(true).open(&path).unwrap();
            file.set_modified(time).unwrap();
        }

        fn ops(
            &self,
            hook: impl Fn(&str, &Path) -> io::Result<()> + Send + Sync + 'static,
        ) -> Extracting<Ops> {
            Extracting::new(
                ops(hook),
                Arc::new(Archives::new(Arc::new(StdEnumerator), |_| None)),
            )
        }

        fn plan(&self, names: &[&str], to: &str) -> Plan {
            self.plan_as(Operation::Copy, names, to)
        }

        fn plan_as(&self, operation: Operation, names: &[&str], to: &str) -> Plan {
            let ending = [".zip", ".7z", ".rar", ".tar", ".tgz", ".gz"]
                .into_iter()
                .find(|e| to.contains(e))
                .unwrap();
            let archive = self.at(to.split_inclusive(ending).next().unwrap());
            let request = Request {
                operation,
                folder: self.at("src"),
                names: names.iter().map(OsString::from).collect(),
                keep_paths: false,
                destination: Destination::Folder(self.at(to)),
                links: Links::Keep,
                unpack: Unpack::No,
                into: Some(archive),
                only: None,
                new_names: false,
            };
            let planner = Planner {
                enumerator: &self.ops(|_, _| Ok(())),
                same_volume: &|_, _| true,
                cancel: &AtomicBool::new(false),
            };
            planner.plan(&request).unwrap()
        }

        /// One item to a full path in the archive, with another name.
        fn plan_to(&self, names: &[&str], archive: &str, to: &str) -> Plan {
            let request = Request {
                operation: Operation::Copy,
                folder: self.at("src"),
                names: names.iter().map(OsString::from).collect(),
                keep_paths: false,
                destination: Destination::As(self.at(to)),
                links: Links::Keep,
                unpack: Unpack::No,
                into: Some(self.at(archive)),
                only: None,
                new_names: false,
            };
            let planner = Planner {
                enumerator: &self.ops(|_, _| Ok(())),
                same_volume: &|_, _| true,
                cancel: &AtomicBool::new(false),
            };
            planner.plan(&request).unwrap()
        }

        fn run_with(
            &self,
            plan: &Plan,
            archive: &str,
            ops: Extracting<Ops>,
            answers: &[Answer],
        ) -> Report {
            let steps = plan.steps(&ops).unwrap();
            self.run_steps(steps, archive, ops, answers)
        }

        /// Deletes `names` in `folder` of an archive.
        fn delete(&self, folder: &str, names: &[&str], answers: &[Answer]) -> Report {
            let archive = folder.split('/').next().unwrap();
            let names: Vec<_> = names.iter().map(OsString::from).collect();
            let steps = archives().deletion(&self.at(folder), &names).unwrap().0;
            self.run_steps(steps, archive, self.ops(|_, _| Ok(())), answers)
        }

        fn run_steps(
            &self,
            steps: Steps,
            archive: &str,
            ops: Extracting<Ops>,
            answers: &[Answer],
        ) -> Report {
            let packing = Packing {
                archive: self.at(archive),
                local: |_| None,
                clock: |_| Some([2024, 7, 15, 10, 30, 0]),
                level: LEVEL,
                remove_sources: self.1.get(),
                rar: std::env::var("FERRUM_WINRAR")
                    .ok()
                    .and_then(|folder| crate::archive::rar::packer(&folder)),
            };
            let job = start(
                steps,
                Arc::new(ops),
                packing,
                Options::default(),
                None,
                Arc::new(|| {}),
            )
            .unwrap();
            let mut answers = answers.iter();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(report) = job.report() {
                    assert!(answers.next().is_none(), "fewer failures than expected");
                    return report;
                }
                if let Some(failure) = job.question() {
                    let answer = answers.next();
                    job.answer(*answer.unwrap_or_else(|| panic!("unexpected {failure:?}")));
                }
                assert!(Instant::now() < deadline, "job hangs");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn run(&self, plan: &Plan, archive: &str) -> Report {
            self.run_with(plan, archive, self.ops(|_, _| Ok(())), &[])
        }

        /// Everything in the archive, read with checksums.
        fn contents(&self, archive: &str) -> Vec<String> {
            fn add(archive: &Archive, dir: &Path, out: &mut Vec<String>) {
                let mut entries = Vec::new();
                archive
                    .list(dir, &mut |e| {
                        entries.push(e);
                        std::ops::ControlFlow::Continue(())
                    })
                    .unwrap();
                if entries.is_empty() {
                    out.push(format!("{}/", dir.display()).replace('\\', "/"));
                }
                for entry in entries {
                    let path = dir.join(entry.name());
                    if entry.is_dir() {
                        add(archive, &path, out);
                        continue;
                    }
                    let member = archive.member(&path).unwrap();
                    let mut data = Vec::new();
                    archives()
                        .unpack(archive, &member, &mut |piece| {
                            data.extend_from_slice(piece);
                            Ok(())
                        })
                        .unwrap();
                    let text = String::from_utf8_lossy(&data[..data.len().min(20)]).into_owned();
                    out.push(format!("{}={text}", path.display()).replace('\\', "/"));
                }
            }
            let mut out = Vec::new();
            let archive = Archive::open(&self.at(archive), |_| None).unwrap();
            assert_eq!(archive.note(), None);
            add(&archive, Path::new(""), &mut out);
            out.sort();
            out
        }

        fn files(&self) -> Vec<String> {
            let names = std::fs::read_dir(&self.0).unwrap();
            let mut names: Vec<_> = names
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One of everything, in archive `name`, and what it holds.
    fn pack_all(p: &Place, name: &str) -> (Report, Vec<String>, Vec<String>) {
        let long = format!("deep/{}/{}.txt", "a".repeat(80), "b".repeat(80));
        for (file, text) in [
            ("src/docs/Grüße 中文.txt", "umlaut".to_owned()),
            ("src/docs/empty", String::new()),
            (&format!("src/docs/{long}"), "long".to_owned()),
            ("src/one.txt", "same again ".repeat(40_000)),
            ("src/two.bin", "x".to_owned()),
        ] {
            p.file(file, text);
        }
        std::fs::create_dir_all(p.at("src/docs/none")).unwrap();
        let report = p.run(&p.plan(&["docs", "one.txt", "two.bin"], name), name);
        p.file("zip.txt", "");
        p.1.set(false);
        let zip = p.at("compare.zip");
        let _ = std::fs::remove_file(&zip);
        let mut expected = Vec::new();
        if p.at("src/one.txt").exists() {
            p.run(
                &p.plan(&["docs", "one.txt", "two.bin"], "compare.zip"),
                "compare.zip",
            );
            expected = p.contents("compare.zip");
        }
        (report, p.contents(name), expected)
    }

    #[test]
    fn the_other_formats_hold_the_same_as_zip() {
        for name in ["n.7z", "n.tar", "n.tgz"] {
            let p = Place::new(&format!("formats-{}", &name[2..]));
            let (report, found, expected) = pack_all(&p, name);
            assert!(report.is_clean(), "{name}: {}", report.details());
            assert_eq!(report.done.files, 5, "{name}");
            assert_eq!(found, expected, "{name}");
            assert!(expected.len() > 5);
            let size = std::fs::metadata(p.at(name)).unwrap().len();
            assert_eq!(size < 100_000, name != "n.tar", "{name}: {size}");
        }
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn winrar_packs_the_same_as_zip() {
        let p = Place::new("formats-rar");
        let (report, found, expected) = pack_all(&p, "n.rar");
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(found, expected);
        assert!(!p.files().iter().any(|f| f.contains(".lst")));
    }

    /// Moves, new places, new names, replacing and deleting, step by step.
    fn change_all(name: &str) {
        let p = Place::new(&format!("change-{}", &name[2..]));
        for (file, text) in [
            ("src/docs/deep/b.txt", "b"),
            ("src/docs/Grüße 中文.txt", "g"),
            ("src/docs/none.txt", ""),
            ("src/one.txt", "one"),
            ("src/ lead.txt", "lead"),
            ("src/other/one.txt", "other one"),
            ("src/more/two.txt", "two"),
        ] {
            p.file(file, text);
        }
        std::fs::create_dir(p.at("src/docs/empty")).unwrap();
        let start = p.plan(&["docs", "one.txt"], name);
        assert!(p.run(&start, name).is_clean());
        // Into a new folder, a whole folder, and a file with a space first.
        let to = format!("{name}/Käse 中/in");
        let plan = p.plan_as(Operation::Move, &["docs", " lead.txt"], &to);
        let report = p.run(&plan, name);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!((report.done.files, report.done.folders), (4, 3));
        assert!(!p.at("src/docs").exists() && !p.at("src/ lead.txt").exists());
        let old = [
            "docs/Grüße 中文.txt=g",
            "docs/deep/b.txt=b",
            "docs/empty/",
            "docs/none.txt=",
            "one.txt=one",
        ];
        let new = [
            "Käse 中/in/ lead.txt=lead",
            "Käse 中/in/docs/Grüße 中文.txt=g",
            "Käse 中/in/docs/deep/b.txt=b",
            "Käse 中/in/docs/empty/",
            "Käse 中/in/docs/none.txt=",
        ];
        assert_eq!(p.contents(name), [&new[..], &old[..]].concat());
        // Beside the old one, and in place of it, from several folders.
        p.file("src/one.txt", "newer one");
        let mut plan = p.plan(&["one.txt", "more/two.txt"], name);
        plan.decide_all(Choice::KeepBoth);
        let report = p.run(&plan, name);
        assert!(report.is_clean(), "{}", report.details());
        let mut plan = p.plan(&["other/one.txt"], name);
        plan.decide_all(Choice::Overwrite);
        assert!(p.run(&plan, name).is_clean());
        let found = p.contents(name);
        assert_eq!(found.len(), 12);
        for file in ["one (2).txt=newer one", "one.txt=other one", "two.txt=two"] {
            assert!(found.iter().any(|f| f == file), "{found:?}");
        }
        // A folder with another name, over a file that is there.
        p.file("src/docs/deep/b.txt", "new b");
        p.file("src/docs/c.txt", "c");
        let mut request_name = p.plan_to(&["docs"], name, &format!("{name}/papers"));
        assert!(p.run(&request_name, name).is_clean());
        request_name = p.plan_to(&["one.txt"], name, &format!("{name}/two.txt"));
        request_name.decide_all(Choice::Overwrite);
        assert!(p.run(&request_name, name).is_clean());
        let found = p.contents(name);
        for file in [
            "papers/c.txt=c",
            "papers/deep/b.txt=new b",
            "two.txt=newer one",
        ] {
            assert!(found.iter().any(|f| f == file), "{found:?}");
        }
        assert_eq!(found.len(), 14);
        // Deleting: a file only where it is, and folders with all in them.
        let report = p.delete(name, &["one.txt", "DOCS", "Käse 中", "papers"], &[]);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(report.done.recycled, 6 + 1 + 9 + 4);
        assert_eq!(
            p.contents(name),
            ["one (2).txt=newer one", "two.txt=newer one"]
        );
        assert_eq!(p.files(), [name, "src"]);
        let sources = std::fs::read_dir(p.at("src")).unwrap();
        let sources = sources.map(|e| e.unwrap().file_name().into_string().unwrap());
        assert!(!sources.into_iter().any(|n| n.starts_with("__rar")));
        // What is there twice, or was changed, is not touched.
        let before = std::fs::read(p.at(name)).unwrap();
        let steps = archives()
            .deletion(&p.at(name), &["two.txt".into()])
            .unwrap()
            .0;
        p.file("src/two.txt", "a longer two");
        let mut plan = p.plan(&["two.txt"], name);
        plan.decide_all(Choice::Overwrite);
        assert!(p.run(&plan, name).is_clean());
        let now = std::fs::read(p.at(name)).unwrap();
        assert_ne!(before, now);
        let report = p.run_steps(steps, name, p.ops(|_, _| Ok(())), &[Answer::Skip]);
        assert_eq!((report.failed.len(), report.done.recycled), (1, 0));
        assert_eq!(std::fs::read(p.at(name)).unwrap(), now);
        assert_eq!(p.files(), [name, "src"]);
    }

    #[test]
    fn a_zip_archive_can_be_changed() {
        change_all("n.zip");
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn a_rar_archive_can_be_changed() {
        change_all("n.rar");
    }

    /// Edits a file in an archive, and saves it there.
    fn edit_in(name: &str) {
        use crate::edit::bytes::Memory;
        use crate::edit::save::{Failure, Progress};
        use crate::edit::{Editor, archived};
        let p = Place::new(&format!("edit-{name}"));
        p.file("src/docs/a.txt", "one");
        p.file("src/docs/b.txt", "other");
        let steps = p
            .plan(&["docs"], name)
            .steps(&p.ops(|_, _| Ok(())))
            .unwrap();
        let report = p.run_steps(steps, name, p.ops(|_, _| Ok(())), &[]);
        assert!(report.is_clean(), "{report:?}");
        let archives = Arc::new(archives());
        let way = archived::Way {
            archives: archives.clone(),
            ops: Arc::new(Extracting::new(ops(|_, _| Ok(())), archives.clone())),
            packing: Packing {
                archive: p.at(name),
                local: |_| None,
                clock: |_| None,
                level: LEVEL,
                remove_sources: false,
                rar: archives.rar(),
            },
            temp: p.at(""),
        };
        let path = p.at(name).join("docs").join("a.txt");
        let (go, progress) = (AtomicBool::new(false), Progress::default());
        let old = archived::stamp(&archives, &path).unwrap();
        let bytes = archives.to_edit(&path, &go).unwrap();
        let mut editor = Editor::new(Arc::new(Memory(bytes)), None).unwrap();
        editor.type_text("new ").unwrap();
        archived::save(editor.content(), &path, old, &way, &progress).unwrap();
        assert_eq!(archives.to_edit(&path, &go).unwrap(), b"new one");
        let other = path.with_file_name("b.txt");
        assert_eq!(archives.to_edit(&other, &go).unwrap(), b"other");
        // What it was before is not there any more.
        let again = archived::save(editor.content(), &path, old, &way, &progress);
        assert_eq!(again, Err(Failure::Changed));
        progress
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let again = archived::save(editor.content(), &path, None, &way, &progress);
        assert_eq!(again, Err(Failure::Cancelled));
        // Nothing else is left: the archive and the folder of the sources.
        assert_eq!(std::fs::read_dir(p.at("")).unwrap().count(), 2);
    }

    #[test]
    fn a_file_in_a_zip_archive_can_be_edited() {
        edit_in("n.zip");
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn a_file_in_a_rar_archive_can_be_edited() {
        edit_in("n.rar");
        let p = Place::new("edit-locked");
        p.file("src/a.txt", "secret");
        p.file("src/b.tar", "x");
        rar(
            &p,
            &["a", "-cfg-", "-inul", "-psecret", "--", "../p.rar", "a.txt"],
        );
        let error = archives().to_edit(&p.at("p.rar").join("a.txt"), &AtomicBool::new(false));
        assert!(error.unwrap_err().to_string().contains("password"));
    }

    /// `Rar.exe` of the tests with `args`, in folder `src`.
    fn rar(p: &Place, args: &[&str]) {
        let folder = std::env::var("FERRUM_WINRAR").expect("the folder of WinRAR");
        let status = std::process::Command::new(Path::new(&folder).join("Rar.exe"))
            .args(args)
            .current_dir(p.at("src"))
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    #[test]
    #[ignore = "needs WinRAR; run with FERRUM_WINRAR set to its folder"]
    fn special_rar_archives_are_changed_or_left_alone() {
        let p = Place::new("special-rar");
        for file in ["a.txt", "b.txt", "c.txt", "new.txt"] {
            p.file(&format!("src/{file}"), file.repeat(5000));
        }
        let all = ["a.txt", "b.txt", "c.txt"];
        let make = |name: &str, switches: &[&str]| {
            let start = ["a", "-cfg-", "-inul"].iter().chain(switches);
            let archive = format!("../{name}");
            let args: Vec<_> = start.copied().chain(["--", &archive]).chain(all).collect();
            rar(&p, &args);
        };
        make("solid.rar", &["-s", "-ma5"]);
        make("four.rar", &["-s", "-ma4"]);
        make("secret.rar", &["-psecret"]);
        make("both.rar", &["-psecret", "-s"]);
        make("locked.rar", &["-k"]);
        for name in ["solid.rar", "four.rar", "secret.rar"] {
            let report = p.run(&p.plan(&["new.txt"], name), name);
            assert!(report.is_clean(), "{name}: {}", report.details());
            let report = p.delete(name, &["a.txt"], &[]);
            assert!(report.is_clean(), "{name}: {}", report.details());
            let index = Archive::open(&p.at(name), |_| None).unwrap();
            let left: Vec<_> = index.everything().into_keys().collect();
            assert_eq!(left, ["b.txt", "c.txt", "new.txt"], "{name}");
        }
        assert_eq!(p.contents("solid.rar").len(), 3);
        for (name, reason) in [("both.rar", "password"), ("locked.rar", "locked")] {
            let before = std::fs::read(p.at(name)).unwrap();
            let report = p.delete(name, &["a.txt"], &[Answer::Retry, Answer::Skip]);
            assert!(
                report.failed[0].error.to_string().contains(reason),
                "{name}"
            );
            assert_eq!(std::fs::read(p.at(name)).unwrap(), before);
        }
        // A RAR archive without files does not exist.
        let report = p.delete("solid.rar", &["b.txt", "c.txt", "new.txt"], &[Answer::Skip]);
        assert!(
            report.failed[0]
                .error
                .to_string()
                .contains("cannot be empty")
        );
        assert_eq!(p.contents("solid.rar").len(), 3);
        // A file that is skipped stays, and so does what it would replace.
        p.file("src/b.txt", "newer");
        let mut plan = p.plan_as(Operation::Move, &["b.txt", "a.txt"], "solid.rar");
        plan.decide_all(Choice::Overwrite);
        std::fs::write(p.at("src/b.txt"), "changed since").unwrap();
        let ops = p.ops(|_, _| Ok(()));
        let report = p.run_with(&plan, "solid.rar", ops, &[Answer::Skip]);
        assert_eq!((report.failed.len(), report.done.files), (1, 1));
        assert!(p.at("src/b.txt").exists() && !p.at("src/a.txt").exists());
        assert!(p.contents("solid.rar")[1].starts_with("b.txt=b.txtb.txt"));
        assert_eq!(p.contents("solid.rar").len(), 4);
        assert!(!p.files().iter().any(|f| f.starts_with('~')));
    }

    #[test]
    fn everything_in_a_zip_archive_can_be_deleted() {
        let p = Place::new("empty-zip");
        strange(&p);
        // These folders are not in the index themselves.
        let left = |names: &[&str]| {
            let names: Vec<_> = names.iter().map(OsString::from).collect();
            archives().deletion(&p.at("a.zip/docs"), &names).unwrap().1
        };
        assert_eq!(left(&["old.txt"]), p.at("a.zip").join("docs"));
        assert_eq!(left(&["old.txt", "keep.txt"]), p.at("a.zip"));
        let report = p.delete("a.zip/docs", &["old.txt"], &[]);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(unlocked(&p), ["docs/keep.txt=keep", "last.txt=last"]);
        assert!(secret_is_there(&p));
        let report = p.delete("a.zip", &["docs", "last.txt", "secret.txt"], &[]);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(report.done.recycled, 4);
        let index = Archive::open(&p.at("a.zip"), |_| None).unwrap();
        assert!(index.everything().is_empty());
        p.file("src/new.txt", "new");
        assert!(p.run(&p.plan(&["new.txt"], "a.zip"), "a.zip").is_clean());
        assert_eq!(p.contents("a.zip"), ["new.txt=new"]);
        // The others are only read.
        assert!(p.run(&p.plan(&["new.txt"], "t.tar"), "t.tar").is_clean());
        let before = std::fs::read(p.at("t.tar")).unwrap();
        let report = p.delete("t.tar", &["new.txt"], &[Answer::Skip]);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(std::fs::read(p.at("t.tar")).unwrap(), before);
    }

    #[test]
    fn gzip_holds_one_file() {
        let p = Place::new("gz");
        p.file("src/notes.txt", "some notes");
        let report = p.run(&p.plan(&["notes.txt"], "notes.txt.gz"), "notes.txt.gz");
        assert!(report.is_clean(), "{}", report.details());
        let found = p.contents("notes.txt.gz");
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("notes.txt"), "{found:?}");
        p.file("src/more.txt", "more");
        let plan = p.plan(&["notes.txt", "more.txt"], "both.gz");
        let ops = p.ops(|_, _| Ok(()));
        let report = p.run_with(&plan, "both.gz", ops, &[Answer::Stop]);
        assert!(!report.is_clean() && !p.at("both.gz").exists());
    }

    #[test]
    fn a_new_archive_can_go_without_a_file_that_changed() {
        for name in ["n.7z", "n.tgz", "n.tar", "n.zip"] {
            let p = Place::new(&format!("changed-{}", &name[2..]));
            for file in ["a.txt", "b.txt", "c.txt"] {
                p.file(&format!("src/{file}"), file);
            }
            let plan = p.plan(&["a.txt", "b.txt", "c.txt"], name);
            std::fs::write(p.at("src/b.txt"), "longer than before").unwrap();
            p.1.set(true);
            let ops = p.ops(|_, _| Ok(()));
            let report = p.run_with(&plan, name, ops, &[Answer::Retry, Answer::Skip]);
            assert_eq!(report.failed.len(), 1, "{name}: {}", report.details());
            assert_eq!(p.contents(name).len(), 2, "{name}");
            // Packing moved the others, and only them.
            let left = ["a.txt", "b.txt", "c.txt"].map(|f| p.at(&format!("src/{f}")).exists());
            assert_eq!(left, [false, true, false], "{name}");
        }
    }

    #[test]
    fn moved_folders_go_and_an_existing_archive_stays() {
        let p = Place::new("moved");
        p.1.set(true);
        let (report, found, _) = pack_all(&p, "n.7z");
        assert!(report.is_clean(), "{}", report.details());
        assert!(found.len() > 5);
        assert_eq!(std::fs::read_dir(p.at("src")).unwrap().count(), 0);
        p.file("src/new.txt", "new");
        p.file("there.tar", "not to be lost");
        let ops = p.ops(|_, _| Ok(()));
        let mut plan = p.plan(&["new.txt"], "other.tar");
        let report = p.run_with(&plan, "there.tar", ops, &[Answer::Stop]);
        assert!(!report.is_clean());
        plan = p.plan(&["new.txt"], "other.tar");
        assert!(p.run(&plan, "other.tar").is_clean());
        assert_eq!(std::fs::read(p.at("there.tar")).unwrap(), b"not to be lost");
    }

    #[test]
    fn a_new_archive_holds_everything() {
        let p = Place::new("new");
        p.file("src/d/a.txt", "a".repeat(200_000));
        p.file("src/d/in/Grüße.txt", "hello");
        p.file("src/pic.jpg", "not squeezed");
        p.file("src/none.txt", "");
        std::fs::create_dir(p.at("src/d/empty")).unwrap();
        // Random enough not to shrink, and longer than all buffers.
        let mut state = 1u32;
        let noise: Vec<u8> = (0..300_000)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        p.file("src/noise.bin", &noise);
        let plan = p.plan(&["d", "pic.jpg", "none.txt", "noise.bin"], "x.zip");
        let report = p.run(&plan, "x.zip");
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!((report.done.files, report.done.folders), (5, 3));
        let start = String::from_utf8_lossy(&noise[..20]).into_owned();
        assert_eq!(
            p.contents("x.zip"),
            [
                format!("d/a.txt={}", "a".repeat(20)),
                "d/empty/".to_owned(),
                "d/in/Grüße.txt=hello".to_owned(),
                format!("noise.bin={start}"),
                "none.txt=".to_owned(),
                "pic.jpg=not squeezed".to_owned(),
            ]
        );
        assert!(std::fs::metadata(p.at("x.zip")).unwrap().len() < 310_000);
        let archive = Archive::open(&p.at("x.zip"), |_| None).unwrap();
        let entry = archive.entry(Path::new("d/in/Grüße.txt")).unwrap();
        assert_eq!(
            entry.modified(),
            Some(UNIX_EPOCH + Duration::from_secs(TIME))
        );
        assert_eq!(p.files(), ["src", "x.zip"]);
    }

    /// An archive with what others put there: a program in front, a comment,
    /// a file with a password, another name for the same data.
    fn strange(p: &Place) {
        let mut zip = Zip::default();
        let mut old = spec("docs/old.txt", b"old");
        old.method = 0;
        zip.add(&spec("docs/keep.txt", b"keep"))
            .add(&old)
            .add(&spec("last.txt", b"last"));
        let mut secret = spec("secret.txt", b"scrambled");
        (secret.flags, secret.method) = (1, 0);
        zip.add(&secret);
        let mut bytes = b"program in front".to_vec();
        bytes.extend(zip.finish());
        let len = bytes.len();
        bytes[len - 2..].copy_from_slice(&7u16.to_le_bytes());
        bytes.extend(b"comment");
        std::fs::write(p.at("a.zip"), bytes).unwrap();
    }

    fn secret_is_there(p: &Place) -> bool {
        let archive = Archive::open(&p.at("a.zip"), |_| None).unwrap();
        archive.member(Path::new("secret.txt")).is_some()
    }

    fn unlocked(p: &Place) -> Vec<String> {
        // Reading a locked file fails, so look at the others only.
        let bytes = std::fs::read(p.at("a.zip")).unwrap();
        let at = |what: &[u8]| bytes.windows(what.len()).position(|w| w == what);
        assert!(at(b"scrambled").is_some() && bytes.ends_with(b"comment"));
        assert!(bytes.starts_with(b"program in front"));
        let archive = Archive::open(&p.at("a.zip"), |_| None).unwrap();
        let mut out = Vec::new();
        for name in ["docs/keep.txt", "docs/old.txt", "last.txt", "docs/new.txt"] {
            let Some(member) = archive.member(Path::new(name)) else {
                continue;
            };
            let mut text = Vec::new();
            Content::unpack(&archive, &member, false, &mut |piece| {
                text.extend_from_slice(piece);
                Ok(())
            })
            .unwrap();
            out.push(format!("{name}={}", String::from_utf8(text).unwrap()));
        }
        out
    }

    #[test]
    fn adding_keeps_what_is_there() {
        let p = Place::new("add");
        strange(&p);
        p.file("src/OLD.txt", "newer and longer");
        p.file("src/new.txt", "new");
        let mut plan = p.plan(&["OLD.txt", "new.txt"], "a.zip/docs");
        let conflicts: Vec<_> = plan.conflicts().map(|c| c.target).collect();
        assert_eq!(conflicts, [p.at("a.zip/docs").join("OLD.txt")]);
        plan.decide_all(Choice::Overwrite);
        let report = p.run(&plan, "a.zip");
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(
            unlocked(&p),
            [
                "docs/keep.txt=keep",
                "docs/old.txt=newer and longer",
                "last.txt=last",
                "docs/new.txt=new"
            ]
        );
        assert!(secret_is_there(&p));
        // And once more, on what we wrote ourselves.
        p.file("src/new.txt", "newest");
        let mut plan = p.plan(&["new.txt"], "a.zip/docs");
        plan.decide_all(Choice::Overwrite);
        assert!(p.run(&plan, "a.zip").is_clean());
        assert_eq!(unlocked(&p)[3], "docs/new.txt=newest");
        let bytes = std::fs::read(p.at("a.zip")).unwrap();
        let index = Archive::open(&p.at("a.zip"), |_| None).unwrap();
        assert_eq!((index.duplicates, index.unsafe_names), (0, 0));
        // What was replaced is gone, not only hidden.
        assert!(!bytes.windows(15).any(|w| w == b"docs/old.txtold"));
    }

    #[test]
    fn a_skipped_replacement_leaves_the_old_file() {
        let p = Place::new("skip");
        strange(&p);
        p.file("src/old.txt", "newer");
        p.file("src/new.txt", "new");
        let mut plan = p.plan(&["old.txt", "new.txt"], "a.zip/docs");
        plan.decide_all(Choice::Overwrite);
        std::fs::remove_file(p.at("src/old.txt")).unwrap();
        let report = p.run_with(
            &plan,
            "a.zip",
            p.ops(|_, _| Ok(())),
            &[Answer::Retry, Answer::Skip],
        );
        assert_eq!(report.failed.len(), 1);
        assert_eq!(unlocked(&p)[1], "docs/old.txt=old");
        assert_eq!(unlocked(&p)[3], "docs/new.txt=new");
    }

    #[test]
    fn a_failure_leaves_the_archive_as_it_was() {
        let p = Place::new("fail");
        strange(&p);
        let before = std::fs::read(p.at("a.zip")).unwrap();
        p.file("src/new.txt", "new");
        let plan = p.plan(&["new.txt"], "a.zip");
        let denied = |what: &str, _: &Path| match what {
            "rename" => Err(io::ErrorKind::PermissionDenied.into()),
            _ => Ok(()),
        };
        for answer in [Answer::Skip, Answer::Stop] {
            let report = p.run_with(&plan, "a.zip", p.ops(denied), &[Answer::Retry, answer]);
            assert_eq!((report.failed.len(), report.done.files), (1, 0));
            assert!(report.leftovers.is_empty());
            assert_eq!(std::fs::read(p.at("a.zip")).unwrap(), before);
        }
        // Changed by someone else just before it would be replaced.
        let archive = p.at("a.zip");
        let changed = [&before[..], b"!"].concat();
        let (path, bytes) = (archive.clone(), changed.clone());
        let change = move |what: &str, _: &Path| match what {
            "take after" => std::fs::write(&path, &bytes),
            _ => Ok(()),
        };
        let report = p.run_with(&plan, "a.zip", p.ops(change), &[Answer::Skip]);
        assert_eq!(report.failed[0].error, JobError::TargetChanged);
        assert_eq!(std::fs::read(&archive).unwrap(), changed);
        std::fs::write(&archive, &before).unwrap();
        assert!(p.run(&plan, "a.zip").is_clean());
        assert_eq!(p.files(), ["a.zip", "src"]);
        // The target appeared after planning.
        let report = p.run_with(&plan, "a.zip", p.ops(|_, _| Ok(())), &[Answer::Skip]);
        assert_eq!(report.failed[0].error, JobError::TargetExists);
    }

    #[test]
    fn what_cannot_go_in_is_refused() {
        let p = Place::new("refuse");
        strange(&p);
        p.file("src/x.txt", "x");
        std::fs::copy(p.at("a.zip"), p.at("src/self.zip")).unwrap();
        let plan = p.plan(&["x.txt", "self.zip"], "src/self.zip");
        assert_eq!(plan.refused().len(), 1);
        assert_eq!(plan.refused()[0].reason, Reason::ArchiveItself);
        let error = |to: &str| {
            let archive = p.at(to.split_inclusive(".zip").next().unwrap());
            let planner = Planner {
                enumerator: &p.ops(|_, _| Ok(())),
                same_volume: &|_, _| true,
                cancel: &AtomicBool::new(false),
            };
            planner.missing_in(&archive, &p.at(to)).unwrap_err()
        };
        assert!(error("a.zip/last.txt").contains("not a folder"));
        assert!(error("none/b.zip").contains("does not exist"));
        assert!(error("a.zip/what?").contains('?'));
        std::fs::write(p.at("bad.zip"), "nothing").unwrap();
        assert!(error("bad.zip").contains("not a ZIP archive"));
        assert!(
            p.ops(|_, _| Ok(()))
                .archive_of(&p.at("a.zip/docs"))
                .is_some()
        );
    }

    #[test]
    fn old_entries_move_beyond_4_gb() {
        let mut zip = Zip::default();
        let mut one = spec("a", b"x");
        let time = [0x55, 0x54, 5, 0, 1, 0, 0, 0, 0];
        one.extra = &time;
        zip.add(&one);
        let far = 5 << 30;
        for offset in [far, 7, far + 1] {
            let bytes = moved(&zip.index, offset).unwrap();
            let (head, text) = bytes.split_at(46);
            let end = zip::End {
                count: 1,
                start: 0,
                size: 0,
                before: 0,
                comment: Vec::new(),
            };
            let (place, key) = zip::place_and_key(head.try_into().unwrap(), text, &end);
            assert_eq!((place, key.as_deref()), (offset, Some("a")));
            assert!(bytes.windows(9).any(|w| w == time));
            zip.index = bytes;
        }
    }

    #[test]
    fn more_files_than_16_bits_count() {
        let p = Place::new("many");
        let mut new = New::create(&p.at("m.zip"), None, LEVEL).unwrap();
        for index in 0..70_000 {
            let header = Header {
                name: format!("{}/{index}", index % 100),
                method: 0,
                clock: [0, 33],
                seconds: None,
                attributes: 0,
                large: false,
            };
            // The names alone matter here, and a file each is slow.
            new.index.extend(header.entry(0, [0, 0], 0));
            new.count += 1;
        }
        new.at = 0;
        new.complete(None, &|_| true).unwrap();
        let archive = Archive::open(&p.at("m.zip"), |_| None).unwrap();
        assert!(archive.entry(Path::new("99/69999")).is_some());
    }
}
