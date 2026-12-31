//! New archives in the formats besides ZIP: 7z, TAR, TAR with gzip, a single
//! file with gzip, and RAR, which the program `Rar.exe` writes.
//!
//! Files can only be put into these when they are made, never later, but for
//! RAR. As with ZIP the archive is written under a temporary name, read back
//! and checked, and only then gets its own. When a file fails half-way, what
//! was written of it cannot be taken back, so the archive is begun again,
//! without that file if it is to be skipped.
//!
//! `Rar.exe` works on a copy of an existing archive, and keeps its own
//! temporary files in a folder beside it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use miniz_oxide::deflate::core::CompressorOxide;
use miniz_oxide::deflate::stream::deflate;
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use sevenz_rust2::encoder_options::Lzma2Options;
use sevenz_rust2::{
    ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, SourceReader,
};

use crate::archive::Format;
use crate::archive::pack::Packer;
use crate::archive::packed::{Files, Session};
use crate::archive::rar;
use crate::archive::zip::{self, Archive, crc32};
use crate::jobs::job::{Answer, Failure, Halt, JobError};
use crate::jobs::plan::{Stamp, Step, Totals};
use crate::panel::entry::Entry;

const CHUNK: usize = 64 * 1024;
/// Files are compressed together up to this size: it helps with many small
/// ones, but to get at one all before it have to be unpacked.
const BLOCK: u64 = 64 * 1024 * 1024;
/// For the dictionaries of all threads that compress.
const MEMORY: u64 = 1024 * 1024 * 1024;

/// Something to put into the archive.
struct Item<'a> {
    /// Its place among the steps.
    index: usize,
    source: &'a Path,
    inside: PathBuf,
    /// As archives write it, with `/`.
    name: String,
    /// `None` for a folder.
    stamp: Option<Stamp>,
    /// The file in the archive that it replaces.
    replace: Option<Stamp>,
}

/// Files whose names in the archive are paths below `prefix` that they also
/// have below `folder`.
struct Group<'a> {
    folder: PathBuf,
    prefix: PathBuf,
    items: Vec<(&'a Item<'a>, PathBuf)>,
}

/// `path` as `Rar.exe` writes it.
fn rar_name(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|p| p.to_string_lossy()).collect();
    parts.join("\\")
}

fn key_of(path: &Path, folder: bool) -> String {
    let parts: Vec<_> = path.iter().filter_map(|p| p.to_str()).collect();
    zip::key(&parts) + if folder { "/" } else { "" }
}

/// Sorts the items by what one start of `Rar.exe` can add. The second list
/// has those that need another name, or too many starts.
fn groups<'a>(items: &'a [Item<'a>]) -> (Option<Group<'a>>, Vec<&'a Item<'a>>) {
    let mut groups: Vec<Group> = Vec::new();
    let mut known: HashMap<(PathBuf, PathBuf), usize> = HashMap::new();
    let mut others = Vec::new();
    for item in items {
        let pairs = item.source.iter().rev().zip(item.inside.iter().rev());
        let common = pairs.take_while(|(a, b)| a == b).count();
        let folder = item.source.ancestors().nth(common);
        let (Some(folder), true) = (folder, common > 0) else {
            others.push(item);
            continue;
        };
        let depth = item.inside.iter().count() - common;
        let prefix: PathBuf = item.inside.iter().take(depth).collect();
        let below = item.inside.iter().skip(depth).collect();
        let at = *known
            .entry((folder.to_path_buf(), prefix.clone()))
            .or_insert_with(|| {
                groups.push(Group {
                    folder: folder.to_path_buf(),
                    prefix,
                    items: Vec::new(),
                });
                groups.len() - 1
            });
        groups[at].items.push((item, below));
    }
    groups.sort_by_key(|group| group.items.len());
    let largest = groups.pop();
    for group in groups {
        others.extend(group.items.iter().map(|(item, _)| *item));
    }
    (largest, others)
}

/// What went in, to compare with what comes out.
struct Written {
    inside: PathBuf,
    /// Not known when another program read the file.
    crc: Option<u32>,
    size: u64,
}

/// Why an attempt ended early.
enum Break {
    /// The item at this place among the steps failed.
    Item(usize, Halt),
    Whole(Halt),
}

impl From<io::Error> for Break {
    fn from(error: io::Error) -> Self {
        Break::Whole(error.into())
    }
}

impl From<sevenz_rust2::Error> for Break {
    fn from(error: sevenz_rust2::Error) -> Self {
        io::Error::other(error.to_string()).into()
    }
}

/// Reads one file that must have the size and time it had when planned, and
/// notes how far it got.
struct Source<'a> {
    packer: &'a Packer<'a>,
    item: &'a Item<'a>,
    file: Option<File>,
    before: Stamp,
    /// Bytes of the files before it.
    base: u64,
    /// Those of the steps before it.
    items: u64,
    at: u64,
    crc: u32,
    failed: &'a RefCell<Option<(usize, Halt)>>,
}

impl Source<'_> {
    fn next(&mut self, buf: &mut [u8]) -> Result<usize, Halt> {
        let (runner, source) = (&self.packer.runner, self.item.source);
        let stamp = self.item.stamp.unwrap_or(self.before);
        if runner.shared.cancelled() {
            return Err(Halt::Cancelled);
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                self.before = runner.check_source(source, stamp)?;
                self.packer.show(self.item, self.base, self.items);
                self.file.insert(File::open(source)?)
            }
        };
        let count = file.read(buf)?;
        self.at += count as u64;
        self.crc = crc32(self.crc, &buf[..count]);
        if self.at > self.before.size || count == 0 && self.at < self.before.size {
            return Err(JobError::SourceChanged.into());
        }
        if count == 0 && runner.check_source(source, stamp)? != self.before {
            return Err(JobError::SourceChanged.into());
        }
        let mut state = runner.shared.lock();
        state.progress.current_bytes = self.at;
        Ok(count)
    }
}

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.next(buf).map_err(|halt| {
            *self.failed.borrow_mut() = Some((self.item.index, halt));
            io::Error::other("a file failed")
        })
    }
}

impl Packer<'_> {
    fn show(&self, item: &Item, bytes: u64, items: u64) {
        let mut state = self.runner.shared.lock();
        let progress = &mut state.progress;
        progress.steps = item.index;
        progress.items = items;
        progress.bytes = bytes;
        progress.current = item.source.to_path_buf();
        progress.target = self.packing.archive.join(&item.inside);
        progress.current_bytes = 0;
        progress.current_size = item.stamp.map_or(0, |s| s.size);
    }

    /// Writes a new archive of a format other than ZIP.
    pub(crate) fn run_new(&mut self, steps: &[Step], format: Format) {
        let staged = self.staged(0);
        let mut skipped = HashSet::new();
        let placed = loop {
            let done = self.attempt(steps, format, &staged, &skipped);
            match done {
                Ok((done, lost)) => {
                    self.runner.report.done = done;
                    if !lost.is_empty() {
                        let path = self.packing.archive.clone();
                        self.runner.report.lost.push((path, lost));
                    }
                    break true;
                }
                Err(Break::Whole(error)) => {
                    if !self.again(error) {
                        break false;
                    }
                }
                Err(Break::Item(_, Halt::Cancelled)) => {
                    self.give_up(true);
                    break false;
                }
                Err(Break::Item(index, Halt::Failed(error))) => {
                    if self.runner.shared.cancelled() {
                        self.give_up(true);
                        break false;
                    }
                    let (source, target, _) = steps[index].paths();
                    let failure = Failure {
                        source: Some(source.to_path_buf()),
                        target: target.to_path_buf(),
                        error,
                    };
                    match self.runner.ask(&failure) {
                        Answer::Retry => {}
                        Answer::Stop => {
                            self.give_up(true);
                            break false;
                        }
                        Answer::Skip | Answer::SkipAll => {
                            self.runner.report.failed.push(failure);
                            skipped.insert(index);
                        }
                    }
                }
            }
            // A name this unique is ours.
            let _ = std::fs::remove_file(&staged);
        };
        if !placed && self.runner.ops.remove_file(&staged).is_err() && staged.exists() {
            self.runner.report.leftovers.push(staged);
        }
        if placed {
            self.remove_sources(steps, &skipped);
        }
    }

    /// Writes, checks and names the archive.
    fn attempt(
        &self,
        steps: &[Step],
        format: Format,
        staged: &Path,
        skipped: &HashSet<usize>,
    ) -> Result<(Totals, Vec<String>), Break> {
        let path = &self.packing.archive;
        let old = match std::fs::symlink_metadata(path) {
            Err(_) => None,
            Ok(_) if format == Format::Rar => Some(Archive::open(path, self.packing.local)?),
            Ok(_) => return Err(Break::Whole(JobError::TargetExists.into())),
        };
        let mut items = Vec::new();
        for (index, step) in steps.iter().enumerate() {
            let (source, target, stamp, replace) = match step {
                Step::MakeFolder { source: None, .. }
                | Step::FinishFolder { .. }
                | Step::RemoveFolder { .. } => continue,
                Step::MakeFolder {
                    source: Some(source),
                    target,
                } => (source, target, None, None),
                Step::CopyFile {
                    source,
                    target,
                    stamp,
                    replace,
                    ..
                } => (source, target, Some(*stamp), *replace),
                _ => return Err(io::Error::from(io::ErrorKind::Unsupported).into()),
            };
            if skipped.contains(&index) {
                continue;
            }
            let named = self.name(target);
            let (inside, name) = named.map_err(|e| Break::Item(index, e.into()))?;
            let there = old.as_ref().and_then(|old| old.entry(&inside));
            let problem = match (there.as_ref().map(Stamp::of), replace) {
                (Some(_), None) => Some(JobError::TargetExists),
                (Some(now), Some(then)) if now != then => Some(JobError::TargetChanged),
                _ => None,
            };
            if let Some(problem) = problem {
                return Err(Break::Item(index, problem.into()));
            }
            items.push(Item {
                index,
                source,
                inside,
                name,
                stamp,
                replace,
            });
        }
        // An archive without anything is no use; what failed was said.
        if items.is_empty() {
            return Ok(Default::default());
        }
        let written = match format {
            Format::Seven => self.write_7z(&items, staged)?,
            Format::Rar => self.write_rar(&items, staged, old.as_ref())?,
            Format::Tar => {
                let mut out = File::options().write(true).create_new(true).open(staged)?;
                let written = self.write_tar(&items, &mut out)?;
                out.sync_all()?;
                written
            }
            Format::TarGz => {
                let mut out = Gzip::new(staged, None, self.packing.level)?;
                let written = self.write_tar(&items, &mut out)?;
                out.finish()?;
                written
            }
            Format::Gz => self.write_gz(&items, staged)?,
            Format::Zip => return Err(io::Error::from(io::ErrorKind::Unsupported).into()),
        };
        {
            let mut state = self.runner.shared.lock();
            state.progress.steps = steps.len();
            state.progress.bytes = written.iter().map(|w| w.size).sum();
            state.progress.current_bytes = 0;
            state.progress.current = PathBuf::from("Checking the archive");
        }
        self.check(&written, staged, format)?;
        let lost = self
            .place(staged, old.map(|old| old.stamp()))
            .map_err(Break::Whole)?;
        let done = Totals {
            files: written.len() as u64,
            folders: items.iter().filter(|i| i.stamp.is_none()).count() as u64,
            bytes: written.iter().map(|w| w.size).sum(),
            ..Default::default()
        };
        Ok((done, lost))
    }

    /// Looks the item up again just before it goes in.
    fn entry_of(&self, item: &Item) -> Result<Entry, Break> {
        let entry = self.source_entry(item.source);
        entry.map_err(|e| Break::Item(item.index, e.into()))
    }

    fn source<'a>(
        &'a self,
        item: &'a Item<'a>,
        (base, items): (u64, u64),
        failed: &'a RefCell<Option<(usize, Halt)>>,
    ) -> Source<'a> {
        Source {
            packer: self,
            item,
            file: None,
            before: Stamp {
                size: 0,
                modified: None,
            },
            base,
            items,
            at: 0,
            crc: 0,
            failed,
        }
    }

    /// Copies one file; returns its checksum.
    fn pour(
        &self,
        item: &Item,
        done: (u64, u64),
        out: &mut dyn Write,
        buffer: &mut [u8],
    ) -> Result<u32, Break> {
        let failed = RefCell::new(None);
        let mut source = self.source(item, done, &failed);
        loop {
            let count = source
                .next(buffer)
                .map_err(|halt| Break::Item(item.index, halt))?;
            if count == 0 {
                return Ok(source.crc);
            }
            out.write_all(&buffer[..count])?;
        }
    }

    fn write_tar(&self, items: &[Item], out: &mut dyn Write) -> Result<Vec<Written>, Break> {
        let mut written = Vec::new();
        let mut buffer = vec![0; CHUNK];
        let mut done = (0, 0);
        for item in items {
            let entry = self.entry_of(item)?;
            let size = item.stamp.map_or(0, |s| s.size);
            out.write_all(&tar_header(&item.name, &entry, size))?;
            if item.stamp.is_none() {
                continue;
            }
            let crc = self.pour(item, done, out, &mut buffer)?;
            let rest = (size.next_multiple_of(512) - size) as usize;
            out.write_all(&[0; 512][..rest])?;
            done = (done.0 + size, done.1 + 1);
            written.push(Written {
                inside: item.inside.clone(),
                crc: Some(crc),
                size,
            });
        }
        // Two empty blocks end the archive.
        out.write_all(&[0; 1024])?;
        Ok(written)
    }

    fn write_gz(&self, items: &[Item], staged: &Path) -> Result<Vec<Written>, Break> {
        let [item] = items else {
            return Err(io::Error::other("A .gz file holds one file. Use TGZ for more.").into());
        };
        let Some(stamp) = item.stamp else {
            return Err(io::Error::other("A .gz file cannot hold a folder. Use TGZ.").into());
        };
        let mut out = Gzip::new(staged, stamp.modified, self.packing.level)?;
        let crc = self.pour(item, (0, 0), &mut out, &mut vec![0; CHUNK])?;
        out.finish()?;
        // Readers call it like the archive.
        let name = self.packing.archive.file_name().unwrap_or_default();
        let name = name.to_string_lossy();
        Ok(vec![Written {
            inside: crate::archive::stem(&name).into(),
            crc: Some(crc),
            size: stamp.size,
        }])
    }

    fn write_7z(&self, items: &[Item], staged: &Path) -> Result<Vec<Written>, Break> {
        let out = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(staged)?;
        let mut writer = ArchiveWriter::new(out.try_clone()?)?;
        writer.set_content_methods(vec![lzma2(self.packing.level)]);
        let mut written: Vec<Written> = Vec::new();
        let mut done = (0, 0);
        let mut rest = items;
        while let Some(first) = rest.first() {
            let size = |item: &Item| item.stamp.map_or(0, |s| s.size);
            if size(first) == 0 {
                // Folders and empty files have no data to compress.
                let entry = self.seven_entry(first)?;
                writer.push_archive_entry(entry, None::<&[u8]>)?;
                if first.stamp.is_some() {
                    done.1 += 1;
                    written.push(Written {
                        inside: first.inside.clone(),
                        crc: Some(0),
                        size: 0,
                    });
                }
                rest = &rest[1..];
                continue;
            }
            let mut total = 0;
            let count = rest.iter().take_while(|item| {
                let one = size(item);
                let fits = total == 0 || total + one <= BLOCK;
                total += one;
                one > 0 && fits
            });
            let (block, others) = rest.split_at(count.count());
            rest = others;
            let mut entries = Vec::new();
            for item in block {
                entries.push(self.seven_entry(item)?);
            }
            let failed = RefCell::new(None);
            let mut sources = Vec::new();
            for item in block {
                sources.push(self.source(item, done, &failed));
                done = (done.0 + size(item), done.1 + 1);
            }
            let readers = sources.iter_mut().map(SourceReader::new).collect();
            let pushed = writer.push_archive_entries(entries, readers).map(|_| ());
            let sums: Vec<u32> = sources.iter().map(|s| s.crc).collect();
            drop(sources);
            if let Some((index, halt)) = failed.take() {
                return Err(Break::Item(index, halt));
            }
            pushed?;
            written.extend(block.iter().zip(sums).map(|(item, crc)| Written {
                inside: item.inside.clone(),
                crc: Some(crc),
                size: size(item),
            }));
        }
        writer.finish()?;
        out.sync_all()?;
        Ok(written)
    }

    fn seven_entry(&self, item: &Item) -> Result<ArchiveEntry, Break> {
        let entry = self.entry_of(item)?;
        let mut new = if item.stamp.is_some() {
            ArchiveEntry::new_file(&item.name)
        } else {
            ArchiveEntry::new_directory(&item.name)
        };
        let since = entry
            .modified()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        if let Some(since) = since {
            let ticks = 116_444_736_000_000_000 + (since.as_nanos() / 100) as u64;
            new.last_modified_date = sevenz_rust2::NtTime::from(ticks);
            new.has_last_modified_date = true;
        }
        let given = entry.attributes();
        new.has_windows_attributes = true;
        new.windows_attributes = u32::from(given.read_only)
            | u32::from(given.hidden) << 1
            | u32::from(given.system) << 2
            | if entry.is_dir() { 0x10 } else { 0x20 };
        Ok(new)
    }

    /// Has `Rar.exe` write it, which reads the files by itself. What is in
    /// the `old` archive stays, but for what is replaced.
    fn write_rar(
        &self,
        items: &[Item],
        staged: &Path,
        old: Option<&Archive>,
    ) -> Result<Vec<Written>, Break> {
        // Those it cannot read are asked about before, not lost silently.
        for item in items {
            if let Some(stamp) = item.stamp {
                let opened = self.runner.check_source(item.source, stamp);
                let opened = opened.map_err(Halt::from);
                let opened = opened.and_then(|_| File::open(item.source).map_err(Halt::from));
                opened.map_err(|halt| Break::Item(item.index, halt))?;
            }
        }
        if let Some(first) = items.first() {
            self.show(first, 0, 0);
            self.runner.shared.lock().progress.current = self.packing.archive.clone();
        }
        let rar = Rar::new(self, staged, old)?;
        let size = |items: &mut dyn Iterator<Item = &Item>| -> u64 {
            items.filter_map(|i| i.stamp).map(|s| s.size).sum()
        };
        let (largest, others) = groups(items);
        if let Some(group) = &largest {
            let names = group.items.iter().map(|(_, below)| rar_name(below));
            let total = size(&mut group.items.iter().map(|(item, _)| *item));
            rar.add(&group.folder, &rar_name(&group.prefix), names, total)?;
        }
        if !others.is_empty() {
            // Into a folder in the archive first, then to their places.
            let mut folder = others[0].source.parent().unwrap_or(Path::new(""));
            while !others.iter().all(|i| i.source.starts_with(folder)) {
                folder = folder.parent().ok_or_else(|| {
                    io::Error::other("These files are on different drives. Pack them one by one.")
                })?;
            }
            let below = |item: &Item| {
                let below = item.source.strip_prefix(folder).unwrap_or(item.source);
                rar_name(below)
            };
            let total = size(&mut others.iter().copied());
            let own = &self.runner.tag;
            rar.add(folder, own, others.iter().map(|i| below(i)), total)?;
            let replaced = others.iter().filter(|i| i.replace.is_some());
            let replaced: Vec<_> = replaced.map(|i| rar_name(&i.inside)).collect();
            if !replaced.is_empty() {
                rar.run(&["d"], &replaced, None, 0)?;
            }
            // Renaming a folder would take along what is in it.
            let (files, mut folders): (Vec<&Item>, Vec<&Item>) =
                others.iter().partition(|i| i.stamp.is_some());
            folders.sort_by_key(|i| std::cmp::Reverse(i.inside.iter().count()));
            let pairs = files.into_iter().chain(folders);
            let pairs = pairs.flat_map(|i| [format!("{own}\\{}", below(i)), rar_name(&i.inside)]);
            rar.run(&["rn"], &pairs.collect::<Vec<_>>(), None, 0)?;
        }
        // It took the files as they are now.
        let mut written = Vec::new();
        for item in items {
            let Some(stamp) = item.stamp else {
                continue;
            };
            let now = self.runner.check_source(item.source, stamp);
            now.map_err(|e| Break::Item(item.index, e.into()))?;
            written.push(Written {
                inside: item.inside.clone(),
                crc: None,
                size: stamp.size,
            });
        }
        self.runner.shared.lock().progress.current = PathBuf::from("Checking the archive");
        let mut names = written.iter().filter(|w| w.size > 0).peekable();
        if names.peek().is_some() {
            rar.test(Some(names.map(|w| rar_name(&w.inside)).collect()))?;
        }
        if let Some(old) = old {
            let mut wanted = old.everything();
            for item in items {
                let key = key_of(&item.inside, item.stamp.is_none());
                wanted.insert(key, (item.stamp.map_or(0, |s| s.size), None));
            }
            let found = Archive::open(staged, self.packing.local)?;
            crate::archive::pack::same_as(&wanted, &found.everything())?;
        }
        Ok(written)
    }

    /// Has `Rar.exe` write the `old` archive to `staged` without `names`.
    pub(crate) fn delete_from_rar(
        &self,
        old: &Archive,
        names: &[String],
        staged: &Path,
    ) -> Result<(), Halt> {
        let work = || -> Result<(), Break> {
            if names.iter().any(|name| name.contains(['*', '?', '"'])) {
                return Err(io::Error::other(
                    "Rar cannot delete files with *, ? or \" in their names.",
                )
                .into());
            }
            let rar = Rar::new(self, staged, Some(old))?;
            rar.run(&["d"], names, None, 0)?;
            self.runner.shared.lock().progress.current = PathBuf::from("Checking the archive");
            if let Some(Files::Rar(files)) = &old.packed
                && files.depend_on_each_other()
            {
                rar.test(None)?;
            }
            Ok(())
        };
        work().map_err(|error| match error {
            Break::Item(_, halt) | Break::Whole(halt) => halt,
        })
    }

    /// Reads the archive back as anyone would.
    fn check(&self, written: &[Written], staged: &Path, format: Format) -> Result<(), Break> {
        let wrong = || io::Error::other("The new archive is not as it should be.");
        let shared = self.runner.shared;
        let go_on = |_: &[u8]| match shared.cancelled() {
            true => Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped.")),
            false => Ok(()),
        };
        // Its temporary name does not say what a single file is called.
        let named = (format == Format::Gz).then(|| written[0].inside.clone());
        let archive = Archive::open_named(staged, self.packing.local, named.as_deref())?;
        let mut session = Session::default();
        for file in written {
            let member = archive.member(&file.inside).ok_or_else(wrong)?;
            if member.size != file.size {
                return Err(wrong().into());
            }
            let (Some(crc), Some(files), Some(order)) = (file.crc, &archive.packed, member.order)
            else {
                continue;
            };
            let mut found = 0;
            let read = files.unpack(None, staged, None, &mut session, order, &mut |piece| {
                found = crc32(found, piece);
                go_on(piece)
            });
            if shared.cancelled() {
                return Err(Break::Whole(Halt::Cancelled));
            }
            read?;
            if found != crc {
                return Err(wrong().into());
            }
        }
        Ok(())
    }

    /// After packing: deletes what is in the archive now, if asked to. When
    /// moving, the steps say which.
    pub(crate) fn remove_sources(&mut self, steps: &[Step], skipped: &HashSet<usize>) {
        let all = self.packing.remove_sources;
        for (index, step) in steps.iter().enumerate() {
            if let Step::CopyFile {
                source,
                stamp,
                remove_source,
                ..
            } = step
                && (all || *remove_source)
                && !skipped.contains(&index)
            {
                let same = self.runner.check_source(source, *stamp);
                let removed = same.and_then(|_| Ok(self.runner.ops.remove_file(source)?));
                self.runner.keep_on_error(source, removed);
            }
        }
        // Those in others come later, so go back; one that is not empty stays.
        let packed = steps.iter().enumerate().rev().filter(|_| all);
        let packed = packed.filter_map(|(index, step)| match step {
            Step::MakeFolder { source, .. } if !skipped.contains(&index) => source.as_ref(),
            _ => None,
        });
        let moved = steps.iter().filter_map(|step| match step {
            Step::RemoveFolder { source } => Some(source),
            _ => None,
        });
        for source in packed.chain(moved) {
            let removed = self.runner.ops.remove_folder(source);
            self.runner
                .keep_on_error(source, removed.map_err(JobError::from));
        }
    }
}

/// `Rar.exe` at work on one archive, with a folder for its temporary files.
struct Rar<'a> {
    packer: &'a Packer<'a>,
    program: &'a Path,
    staged: &'a Path,
    folder: PathBuf,
}

impl Drop for Rar<'_> {
    fn drop(&mut self) {
        // The name is ours alone.
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl<'a> Rar<'a> {
    /// Begins with a copy of the `old` archive.
    fn new(packer: &'a Packer, staged: &'a Path, old: Option<&Archive>) -> Result<Self, Break> {
        let program = packer.packing.rar.as_deref().ok_or_else(|| {
            io::Error::other(
                "RAR archives are written by the program Rar. Set its folder in Options > \
                 Settings > Programs.",
            )
        })?;
        let folder = packer.staged(1);
        std::fs::create_dir(&folder)?;
        let rar = Self {
            packer,
            program,
            staged,
            folder,
        };
        if let Some(old) = old {
            let mut from = zip::open_unchanged(old.path(), old.stamp())?;
            let mut to = File::options().write(true).create_new(true).open(staged)?;
            let mut buffer = vec![0; 1 << 20];
            loop {
                let count = from.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                to.write_all(&buffer[..count])?;
                let shared = packer.runner.shared;
                if shared.cancelled() {
                    return Err(Break::Whole(Halt::Cancelled));
                }
                shared.lock().progress.bytes += count as u64;
            }
        }
        Ok(rar)
    }

    /// Adds files by their `names` below `folder`, to `prefix` in the archive.
    fn add(
        &self,
        folder: &Path,
        prefix: &str,
        names: impl Iterator<Item = String>,
        total: u64,
    ) -> Result<(), Break> {
        let level = format!("-m{}", self.packer.packing.level.div_ceil(2).min(5));
        let prefix = format!("-ap{prefix}");
        let mut command = vec!["a", "-ol-", &level];
        if prefix.len() > 3 {
            command.push(&prefix);
        }
        self.run(&command, &names.collect::<Vec<_>>(), Some(folder), total)
    }

    /// Checks the files with these names, or all.
    fn test(&self, names: Option<Vec<String>>) -> io::Result<()> {
        let list = self.folder.join("names.lst");
        if let Some(names) = &names {
            rar::write_list(&list, names)?;
        }
        let shared = self.packer.runner.shared;
        rar::test(self.program, self.staged, names.map(|_| &*list), &|| {
            !shared.cancelled()
        })
    }

    /// Runs one command with its switches for `names`. `total` is what it
    /// adds to the progress.
    fn run(
        &self,
        what: &[&str],
        names: &[String],
        folder: Option<&Path>,
        total: u64,
    ) -> Result<(), Break> {
        let shared = self.packer.runner.shared;
        let list = self.folder.join("names.lst");
        rar::write_list(&list, names)?;
        let mut command = Command::new(self.program);
        // No settings of the user's own; only what is listed; names in
        // UTF-16; no question, whatever happens; no comment or banner; the
        // temporary files not in the folder it works in, which is the
        // default.
        command
            .args(what)
            .args(["-cfg-", "-r-", "-scul", "-y", "-idcd"])
            .arg(format!("-w{}", self.folder.display()))
            .arg("--")
            .arg(self.staged)
            .arg(format!("@{}", list.display()))
            .current_dir(folder.unwrap_or(&self.folder))
            .env_remove("RAR")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        let errors = child.stderr.take().map(|mut from| {
            std::thread::spawn(move || {
                let mut text = Vec::new();
                let _ = from.read_to_end(&mut text);
                String::from_utf8_lossy(&text).into_owned()
            })
        });
        // It prints how far it is, as " 42%".
        let percent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let reader = child.stdout.take().map(|from| {
            let percent = percent.clone();
            std::thread::spawn(move || {
                let mut number = 0;
                for byte in BufReader::new(from).bytes().map_while(Result::ok) {
                    match byte {
                        b'0'..=b'9' => number = (number * 10 + u64::from(byte - b'0')) % 1000,
                        b'%' => percent.store(number.min(100), Ordering::Relaxed),
                        _ => number = 0,
                    }
                }
            })
        });
        let before = shared.lock().progress.bytes;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if shared.cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            shared.lock().progress.bytes = before + total / 100 * percent.load(Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        if let Some(reader) = reader {
            let _ = reader.join();
        }
        let errors = errors.and_then(|e| e.join().ok()).unwrap_or_default();
        let Some(status) = status else {
            return Err(Break::Whole(Halt::Cancelled));
        };
        shared.lock().progress.bytes = before + total;
        let code = status.code().unwrap_or(-1);
        let text = match code {
            0 => return Ok(()),
            4 => "The archive is locked against changes.".to_owned(),
            3 | 11 => format!(
                "Rar cannot change this archive ({code}). It is damaged, or its files are \
                 packed as one and protected with a password."
            ),
            _ => format!("Rar.exe failed ({code}). {}", errors.trim()),
        };
        Err(io::Error::other(text).into())
    }
}

/// How 7z compresses. Each thread has a dictionary of its own.
fn lzma2(level: u8) -> EncoderConfiguration {
    if level == 0 {
        return EncoderConfiguration::new(EncoderMethod::COPY);
    }
    let dictionary: u64 = match level {
        1..=3 => 4,
        4..=6 => 8,
        7 => 16,
        8 => 32,
        _ => 64,
    } * 1024
        * 1024;
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    // A dictionary takes some twelve times its size, with the data waiting.
    let threads = (MEMORY / (dictionary * 16)).clamp(1, cores.min(8)) as u32;
    let mut options = Lzma2Options::from_level_mt(level.into(), threads, dictionary * 4);
    options.set_dictionary_size(dictionary as u32);
    EncoderConfiguration::new(EncoderMethod::LZMA2).with_options(options.into())
}

/// Writes a gzip file around what is written to it.
struct Gzip {
    file: File,
    compressor: Box<CompressorOxide>,
    output: Vec<u8>,
    crc: u32,
    size: u32,
}

impl Gzip {
    fn new(path: &Path, modified: Option<SystemTime>, level: u8) -> io::Result<Self> {
        let mut file = File::options().write(true).create_new(true).open(path)?;
        let seconds = modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u32::try_from(d.as_secs()).ok())
            .unwrap_or(0);
        let mut head = vec![0x1F, 0x8B, 8, 0];
        head.extend(seconds.to_le_bytes());
        // Nothing about the level; the system is not known.
        head.extend([0, 255]);
        file.write_all(&head)?;
        let mut compressor = Box::new(CompressorOxide::default());
        compressor.set_format_and_level(DataFormat::Raw, level.min(9));
        Ok(Self {
            file,
            compressor,
            output: vec![0; CHUNK],
            crc: 0,
            size: 0,
        })
    }

    fn deflate(&mut self, mut piece: &[u8], flush: MZFlush) -> io::Result<()> {
        loop {
            let done = deflate(&mut self.compressor, piece, &mut self.output, flush);
            piece = &piece[done.bytes_consumed..];
            self.file.write_all(&self.output[..done.bytes_written])?;
            let ends = flush == MZFlush::Finish;
            match done.status {
                Ok(MZStatus::StreamEnd) => return Ok(()),
                Ok(_) if !ends && piece.is_empty() && done.bytes_written < self.output.len() => {
                    return Ok(());
                }
                Ok(_) => {}
                // Nothing left to do for this piece.
                Err(_) if !ends && piece.is_empty() => return Ok(()),
                Err(_) => return Err(io::Error::other("Packing failed.")),
            }
        }
    }

    fn finish(mut self) -> io::Result<()> {
        self.deflate(&[], MZFlush::Finish)?;
        self.file.write_all(&self.crc.to_le_bytes())?;
        self.file.write_all(&self.size.to_le_bytes())?;
        self.file.sync_all()
    }
}

impl Write for Gzip {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        if !piece.is_empty() {
            self.crc = crc32(self.crc, piece);
            self.size = self.size.wrapping_add(piece.len() as u32);
            self.deflate(piece, MZFlush::None)?;
        }
        Ok(piece.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The largest number eleven octal digits hold.
const OCTAL: u64 = 0o777_7777_7777;

/// A header with, before it, notes on what does not fit into one: names
/// that are long or have other letters than English, and sizes from 8 GB.
fn tar_header(name: &str, entry: &Entry, size: u64) -> Vec<u8> {
    let name = if entry.is_dir() {
        format!("{name}/")
    } else {
        name.to_owned()
    };
    let mut notes = String::new();
    let mut note = |key: &str, value: &str| {
        // The length counts itself.
        let rest = key.len() + value.len() + 3;
        let mut length = rest + 1;
        while rest + length.to_string().len() != length {
            length += 1;
        }
        notes.push_str(&format!("{length} {key}={value}\n"));
    };
    if !name.is_ascii() || name.len() > 100 {
        note("path", &name);
    }
    if size > OCTAL {
        note("size", &size.to_string());
    }
    let mut out = Vec::new();
    let seconds = entry
        .modified()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs().min(OCTAL));
    if !notes.is_empty() {
        out.extend(tar_block(
            "PaxHeader",
            b'x',
            0o644,
            notes.len() as u64,
            seconds,
        ));
        out.extend(notes.as_bytes());
        out.resize(out.len().next_multiple_of(512), 0);
    }
    let (kind, mode) = match (entry.is_dir(), entry.attributes().read_only) {
        (true, _) => (b'5', 0o755),
        (false, true) => (b'0', 0o444),
        (false, false) => (b'0', 0o644),
    };
    out.extend(tar_block(&name, kind, mode, size.min(OCTAL), seconds));
    out
}

fn tar_block(name: &str, kind: u8, mode: u32, size: u64, seconds: u64) -> [u8; 512] {
    let mut block = [0; 512];
    // What programs show that do not know the notes.
    let plain = name.bytes().map(|b| if b.is_ascii() { b } else { b'_' });
    for (to, from) in block[..100].iter_mut().zip(plain) {
        *to = from;
    }
    let mut put =
        |at: usize, text: String| block[at..at + text.len()].copy_from_slice(text.as_bytes());
    put(100, format!("{mode:07o}\0"));
    put(108, format!("{0:07o}\0{0:07o}\0", 0));
    put(124, format!("{size:011o}\0"));
    put(136, format!("{seconds:011o}\0"));
    put(148, " ".repeat(8));
    put(257, "ustar\x0000".to_owned());
    block[156] = kind;
    let sum: u32 = block.iter().map(|&b| u32::from(b)).sum();
    let sum = format!("{sum:06o}\0 ");
    block[148..156].copy_from_slice(sum.as_bytes());
    block
}
