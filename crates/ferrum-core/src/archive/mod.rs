//! Archives as folders. `D:\files\a.zip\docs` is folder `docs` in the
//! archive `a.zip`; [`Archives`] lists such places like any other.
//!
//! These are not paths of the file system. The panel knows when it shows
//! one (`Panel::in_archive`), and the frontend offers no file operation
//! there that would take it for one.

pub mod pack;
mod pack_new;
pub(crate) mod packed;
pub mod rar;
pub(crate) mod rar_key;
mod seven;
mod tar;
mod unzip;
pub mod zip;

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::archive::packed::{Files, GoOn, Session, Sink};
use crate::archive::rar::Locked;
use crate::archive::rar_key::Password;
use crate::archive::zip::{Archive, Content, LocalTime, Member, crc32, open_unchanged};
use crate::jobs::job::{FileId, FileOps, Keep, Losses};
use crate::jobs::plan::{Stamp, Step, Steps};
use crate::panel::entry::Entry;
use crate::panel::loader::Enumerator;
use crate::remote::device;
use crate::tuning;

/// Whether a file of this name opens like a folder.
pub fn is_archive_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    let name = name.to_lowercase();
    name_parts(&name).is_some()
}

/// The name of an archive without its ending, for a folder to unpack to.
pub fn stem(name: &str) -> &str {
    let lower = name.to_lowercase();
    // The lower-case form of an ending has the same length, but what comes
    // before it may not.
    name_parts(&lower)
        .and_then(|(_, ending)| name.get(..name.len() - ending.len()))
        .unwrap_or(name)
}

/// All endings, those within others last.
const ENDINGS: [&str; 13] = [
    ".zip", ".rar", ".7z", ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".txz",
    ".tzst", ".tar", ".gz",
];

fn name_parts(lower: &str) -> Option<(&str, &str)> {
    let ending = ENDINGS.iter().find(|ending| lower.ends_with(**ending))?;
    let (before, ending) = lower.split_at(lower.len() - ending.len());
    (!before.is_empty()).then_some((before, ending))
}

/// The formats that can be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    Seven,
    /// By the program Rar.
    Rar,
    Tar,
    TarGz,
    /// A single file.
    Gz,
}

impl Format {
    pub const ALL: [Format; 6] = [
        Format::Zip,
        Format::Seven,
        Format::Rar,
        Format::Tar,
        Format::TarGz,
        Format::Gz,
    ];

    pub fn ending(self) -> &'static str {
        match self {
            Format::Zip => ".zip",
            Format::Seven => ".7z",
            Format::Rar => ".rar",
            Format::Tar => ".tar",
            Format::TarGz => ".tgz",
            Format::Gz => ".gz",
        }
    }

    /// What the name of a new archive asks for; `None` for formats that can
    /// only be read, and for other names.
    pub fn of(name: &OsStr) -> Option<Format> {
        let name = name.to_string_lossy().to_lowercase();
        let (_, ending) = name_parts(&name)?;
        match ending {
            ".tar.gz" => Some(Format::TarGz),
            _ => Format::ALL.into_iter().find(|f| f.ending() == ending),
        }
    }
}

/// Whether files can be put into an existing archive of this name, and
/// deleted from it. For RAR that takes the program Rar.
pub fn can_change(name: &OsStr) -> bool {
    matches!(Format::of(name), Some(Format::Zip | Format::Rar))
}

/// The places where `path` may enter an archive, with the rest of the path.
/// Going by names only: a folder can be called `a.zip` as well.
fn candidates(path: &Path) -> impl Iterator<Item = (PathBuf, PathBuf)> + '_ {
    let mut so_far = PathBuf::new();
    let mut rest = path.components();
    std::iter::from_fn(move || {
        loop {
            let component = rest.next()?;
            so_far.push(component);
            if matches!(component, Component::Normal(name) if is_archive_name(name)) {
                return Some((so_far.clone(), rest.as_path().to_path_buf()));
            }
        }
    })
}

/// Whether `path` could be in an archive, going by its names.
pub fn may_be_inside(path: &Path) -> bool {
    !device::is_on(path) && candidates(path).next().is_some()
}

/// The archive that `path` is, or is in, and the place inside. Looks at the
/// disk, though only for paths with an archive's name in them.
pub fn locate(path: &Path) -> Option<(PathBuf, PathBuf)> {
    if device::is_on(path) {
        return None;
    }
    candidates(path).find(|(archive, _)| archive.is_file())
}

/// What the panel should know about an archive it shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inside {
    /// Members that are not shown, and why.
    pub note: Option<String>,
    /// The index is being read, which has come this far in percent.
    pub reading: Option<u8>,
}

/// Names of files do not differ by case.
fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "It is not in the archive.")
}

/// Lists archives as folders, and everything else with `inner`.
pub struct Archives {
    inner: Arc<dyn Enumerator>,
    local: LocalTime,
    /// The latest is last.
    open: Mutex<Vec<Arc<Archive>>>,
    /// Where UnRAR and Rar are, as the settings have it.
    programs: Mutex<[String; 2]>,
    /// By archive, until the program ends. They are never written down.
    passwords: Mutex<HashMap<String, Password>>,
    /// The archives that did not open for want of the right password.
    refused: Mutex<HashMap<String, Locked>>,
    /// Of the files in TAR archives, which have none themselves. The latest
    /// is last.
    sums: Mutex<Vec<Sums>>,
}

struct Sums {
    archive: PathBuf,
    stamp: Stamp,
    by_order: Arc<Vec<Option<u32>>>,
}

impl std::fmt::Debug for Archives {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archives").finish_non_exhaustive()
    }
}

impl Archives {
    pub fn new(inner: Arc<dyn Enumerator>, local: LocalTime) -> Self {
        Self {
            inner,
            local,
            open: Mutex::default(),
            programs: Mutex::default(),
            passwords: Mutex::default(),
            refused: Mutex::default(),
            sums: Mutex::default(),
        }
    }

    /// Sets the folders of the programs UnRAR and Rar.
    pub fn set_rar(&self, unrar: &str, rar: &str) {
        let mut programs = self.programs.lock().unwrap_or_else(|e| e.into_inner());
        *programs = [unrar.to_owned(), rar.to_owned()];
    }

    /// The program that packs and changes RAR archives, if it is there.
    pub fn rar(&self) -> Option<PathBuf> {
        rar::packer(&self.programs.lock().unwrap_or_else(|e| e.into_inner())[1])
    }

    /// The program that unpacks them. Rar can do that as well.
    pub fn unrar(&self) -> Option<PathBuf> {
        let programs = self.programs.lock().unwrap_or_else(|e| e.into_inner());
        programs.iter().find_map(|folder| rar::program(folder))
    }

    /// Whether an archive of this name cannot be unpacked for want of a
    /// program.
    pub fn needs_unrar(&self, name: &OsStr) -> bool {
        Format::of(name) == Some(Format::Rar) && self.unrar().is_none()
    }

    fn password(&self, archive: &Path) -> Option<Password> {
        let known = self.passwords.lock().unwrap_or_else(|e| e.into_inner());
        known.get(&lower(archive)).cloned()
    }

    /// Why the archive did not open the last time, if that was for want of
    /// the right password.
    pub fn refused(&self, archive: &Path) -> Option<Locked> {
        let refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        refused.get(&lower(archive)).copied()
    }

    /// Whether unpacking the archive needs a password that is not known yet.
    /// Reads its index, which may take a while.
    pub fn locked(&self, archive: &Path) -> Option<Locked> {
        let index = match self.index(archive) {
            Ok(index) => index,
            Err(error) => return Locked::of(&error),
        };
        let Some(Files::Rar(files)) = &index.packed else {
            return None;
        };
        let password = self.password(archive);
        (files.opened_by(password.as_ref()) == Some(false)).then_some(Locked {
            names: false,
            wrong: password.is_some(),
        })
    }

    /// Keeps the password of an archive, unless it is wrong.
    pub fn unlock(&self, archive: &Path, password: &str) -> io::Result<()> {
        let password = Password::new(password);
        let index = Archive::open_slowly(archive, self.local, Some(&password), &mut |_| true)?;
        if let Some(Files::Rar(files)) = &index.packed {
            let wrong = || Locked::error(false, true);
            match files.opened_by(Some(&password)) {
                Some(true) => {}
                Some(false) => return Err(wrong()),
                None => {
                    if let Some((program, order)) = self.unrar().zip(files.sample()) {
                        let program = Some(program.as_path());
                        let each = &mut |_: &[u8]| Ok(());
                        rar::unpack(program, archive, files, order, Some(&password), each)?;
                    }
                }
            }
        }
        let lock = |e: std::sync::PoisonError<_>| e.into_inner();
        let key = lower(archive);
        self.passwords
            .lock()
            .unwrap_or_else(lock)
            .insert(key, password);
        self.keep(Arc::new(index));
        Ok(())
    }

    /// Unpacks a file from start to end. Only when this succeeds were all
    /// the pieces right. An empty piece asks whether to go on.
    pub(crate) fn unpack(
        &self,
        archive: &Archive,
        member: &Member,
        each: &mut Sink,
    ) -> io::Result<()> {
        self.unpack_on(archive, member, &mut Session::default(), each)
    }

    fn unpack_on(
        &self,
        archive: &Archive,
        member: &Member,
        session: &mut Session,
        each: &mut Sink,
    ) -> io::Result<()> {
        match (&archive.packed, member.order) {
            (Some(files), Some(order)) => {
                let _unchanged = open_unchanged(archive.path(), archive.stamp())?;
                let unrar = self.unrar();
                let password = self.password(archive.path());
                let done = files.unpack(
                    unrar.as_deref(),
                    archive.path(),
                    password.as_ref(),
                    session,
                    order,
                    each,
                );
                if let Err(error) = &done
                    && Locked::of(error).is_some_and(|locked| locked.wrong)
                {
                    // So that it is asked for again. One that opens the names
                    // is still needed for them.
                    let mut known = self.passwords.lock().unwrap_or_else(|e| e.into_inner());
                    if !files.are_hidden() {
                        known.remove(&lower(archive.path()));
                    }
                }
                done
            }
            _ => Content::unpack(archive, member, false, each).map(|_| ()),
        }
    }

    /// The archive's index, read again only when the file has changed.
    fn index(&self, path: &Path) -> io::Result<Arc<Archive>> {
        self.index_slowly(path, &mut |_| true)
    }

    fn index_slowly(&self, path: &Path, go_on: &mut GoOn) -> io::Result<Arc<Archive>> {
        let metadata = std::fs::metadata(path)?;
        let stamp = Stamp {
            size: metadata.len(),
            modified: metadata.modified().ok(),
        };
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = open.iter().position(|a| a.path() == path) {
            let known = open.remove(at);
            if known.stamp() == stamp {
                open.push(known.clone());
                return Ok(known);
            }
        }
        drop(open);
        let password = self.password(path);
        let opened = Archive::open_slowly(path, self.local, password.as_ref(), go_on);
        let mut refused = self.refused.lock().unwrap_or_else(|e| e.into_inner());
        match opened.as_ref().err().and_then(Locked::of) {
            Some(locked) => refused.insert(lower(path), locked),
            None => refused.remove(&lower(path)),
        };
        drop(refused);
        let archive = Arc::new(opened?);
        self.keep(archive.clone());
        Ok(archive)
    }

    fn keep(&self, archive: Arc<Archive>) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|a| a.path() != archive.path());
        if open.len() >= tuning::numbers().archives_open as usize {
            open.remove(0);
        }
        open.push(archive);
    }

    /// The checksums of all files in a TAR archive, kept for the next one.
    fn tar_sums(
        &self,
        archive: &Archive,
        files: &crate::archive::tar::Files,
        each: &mut Sink,
    ) -> io::Result<Arc<Vec<Option<u32>>>> {
        let known = |sums: &[Sums]| {
            sums.iter()
                .find(|s| s.archive == archive.path() && s.stamp == archive.stamp())
                .map(|s| s.by_order.clone())
        };
        let lock = || self.sums.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = known(&lock()) {
            return Ok(found);
        }
        let _unchanged = open_unchanged(archive.path(), archive.stamp())?;
        let by_order = Arc::new(files.checksums(archive.path(), each)?);
        let mut sums = lock();
        sums.retain(|s| s.archive != archive.path());
        if sums.len() >= tuning::numbers().archives_open as usize {
            sums.remove(0);
        }
        sums.push(Sums {
            archive: archive.path().to_path_buf(),
            stamp: archive.stamp(),
            by_order: by_order.clone(),
        });
        Ok(by_order)
    }

    /// File `inside` the archive.
    fn find(&self, archive: &Path, inside: &Path) -> io::Result<(Arc<Archive>, Member, Entry)> {
        let archive = self.index(archive)?;
        let found = archive.member(inside).zip(archive.entry(inside));
        let (member, entry) = found.ok_or_else(missing)?;
        Ok((archive, member, entry))
    }

    /// The steps that delete `names` in `folder`, which is an archive or in
    /// one. Also the folder that will be left of `folder`: archives need not
    /// list a folder, and then it ends with the last file in it.
    pub fn deletion(&self, folder: &Path, names: &[OsString]) -> io::Result<(Steps, PathBuf)> {
        let (path, inside) = locate(folder).ok_or_else(missing)?;
        let archive = self.index(&path)?;
        if archive.packed.as_ref().is_some_and(Files::are_hidden) {
            return Err(Locked::error(true, false));
        }
        let mut steps = Steps::default();
        let places: HashSet<PathBuf> = names.iter().map(|name| inside.join(name)).collect();
        for name in names {
            let place = inside.join(name);
            // What is in a folder of the list goes with it.
            if place
                .ancestors()
                .skip(1)
                .any(|above| places.contains(above))
            {
                continue;
            }
            let step = archive.deletion(&path, &place).ok_or_else(missing)?;
            steps.totals.recycled += step.items();
            steps.steps.push(step);
        }
        let below = |path: &Path| {
            let parts: Vec<_> = path.iter().filter_map(|p| p.to_str()).collect();
            zip::key(&parts) + "/"
        };
        let gone: Vec<String> = places.iter().map(|place| below(place)).collect();
        let stays: Vec<String> = archive
            .everything()
            .into_keys()
            .filter(|key| {
                let key = format!("{key}/");
                !gone.iter().any(|gone| key.starts_with(gone.as_str()))
            })
            .collect();
        let left = inside.ancestors().find(|above| {
            let start = below(above);
            above.as_os_str().is_empty() || stays.iter().any(|key| key.starts_with(&start))
        });
        let left = match left {
            Some(left) if !left.as_os_str().is_empty() => path.join(left),
            _ => path,
        };
        Ok((steps, left))
    }

    /// The file at `path` inside an archive, to be changed there.
    pub fn to_edit(&self, path: &Path, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
        let (archive, inside) = locate(path).ok_or_else(missing)?;
        if !archive.file_name().is_some_and(can_change) {
            return Err(io::Error::other(
                "Files can only be changed in ZIP and RAR archives. F3 shows this one.",
            ));
        }
        let (index, member, _) = self.find(&archive, &inside)?;
        if let (Some(Files::Rar(files)), Some(order)) = (&index.packed, member.order)
            && (files.are_hidden() || files.is_locked(order))
        {
            return Err(io::Error::other(
                "This file is protected with a password, which it would lose when it is saved. \
                 F3 shows it.",
            ));
        }
        if member.size > tuning::numbers().archive_view_mb * 1024 * 1024 {
            return Err(io::Error::other(
                "This file is too large to be edited in an archive. Copy it to a folder first.",
            ));
        }
        use crate::source::Source;
        let content = Arc::new(self.content(path, cancel)?);
        let mut source = content.open()?;
        let mut bytes = vec![0; source.len() as usize];
        if source.read_at(0, &mut bytes)? < bytes.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(bytes)
    }

    /// Prepares reading the file at `path` inside an archive; see
    /// [`Content::prepare`].
    pub fn content(&self, path: &Path, cancel: &AtomicBool) -> io::Result<Content> {
        let (archive, inside) = locate(path).ok_or_else(missing)?;
        let (archive, member, _) = self.find(&archive, &inside)?;
        let Some(order) = member.order else {
            return Content::prepare(&archive, &member, cancel);
        };
        if let Some(Files::Tar(files)) = &archive.packed
            && let Some((start, size)) = files.place(order)
        {
            return Ok(Content::part(&archive, start, size));
        }
        if member.size > tuning::numbers().archive_view_mb * 1024 * 1024 {
            return Err(io::Error::other(
                "This file is too large to be viewed in this archive. Copy it to a folder first.",
            ));
        }
        let mut bytes = Vec::new();
        self.unpack(&archive, &member, &mut |piece| {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."));
            }
            bytes.extend_from_slice(piece);
            Ok(())
        })?;
        Ok(Content::whole(&archive, bytes))
    }
}

impl Enumerator for Archives {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        match locate(dir) {
            Some((archive, inside)) => self.index(&archive)?.list(&inside, sink),
            None => self.inner.enumerate(dir, sink),
        }
    }

    fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
        // An archive itself is a file in its folder.
        match locate(dir) {
            Some((archive, inside)) => Ok(self.index(&archive)?.entry(&inside.join(name))),
            None => self.inner.stat(dir, name),
        }
    }

    fn archive_of(&self, dir: &Path) -> Option<PathBuf> {
        locate(dir).map(|(archive, _)| archive)
    }

    fn prepare(&self, dir: &Path, go_on: &mut dyn FnMut(u8) -> bool) {
        if let Some((archive, _)) = locate(dir) {
            // An error comes again when it is listed.
            let _ = self.index_slowly(&archive, go_on);
        }
    }

    fn checksum(&self, path: &Path, go_on: &dyn Fn() -> bool) -> io::Result<Option<u32>> {
        let Some((archive, inside)) = within(path) else {
            return self.inner.checksum(path, go_on);
        };
        let (archive, member, _) = self.find(&archive, &inside)?;
        if let Some(crc) = archive.known_crc(&member)? {
            return Ok(Some(crc));
        }
        let mut each = |_: &[u8]| {
            if go_on() {
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::Interrupted, "Stopped."))
            }
        };
        if let (Some(Files::Tar(files)), Some(order)) = (&archive.packed, member.order) {
            let sums = self.tar_sums(&archive, files, &mut each)?;
            let sum = sums.get(order as usize).copied().flatten();
            return sum
                .map(Some)
                .ok_or_else(crate::archive::packed::unsupported_kind);
        }
        let mut crc = 0;
        self.unpack(&archive, &member, &mut |piece| {
            crc = crc32(crc, piece);
            each(piece)
        })?;
        Ok(Some(crc))
    }

    fn inside_archive(&self, dir: &Path) -> Option<Inside> {
        let (archive, _) = locate(dir)?;
        // An archive that cannot be read fails when it is listed.
        let note = self.index(&archive).ok().and_then(|a| a.note());
        Some(Inside {
            note,
            reading: None,
        })
    }
}

/// File operations whose sources may be in archives, for copying out of
/// them. Nothing in an archive can be changed.
#[derive(Debug)]
pub struct Extracting<O> {
    pub ops: O,
    pub archives: Arc<Archives>,
    streams: Mutex<Vec<Streaming>>,
    /// The file copied last, with the checksum of what was written.
    last: Mutex<Option<(PathBuf, u32)>>,
}

/// An archive whose files are unpacked in one go.
#[derive(Debug)]
struct Streaming {
    archive: PathBuf,
    /// Of files in a RAR archive that will be asked for.
    rar: rar::Stream,
    others: Session,
}

impl<O> Extracting<O> {
    pub fn new(ops: O, archives: Arc<Archives>) -> Self {
        Self {
            ops,
            archives,
            streams: Mutex::default(),
            last: Mutex::default(),
        }
    }

    /// Unpacks a file together with those that follow; `false` when it has
    /// to be unpacked alone, from the start.
    fn unpack_streamed(
        &self,
        archive: &Archive,
        member: &Member,
        each: &mut Sink,
    ) -> io::Result<bool> {
        let (Some(files), Some(order)) = (&archive.packed, member.order) else {
            return Ok(false);
        };
        let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stream) = streams.iter_mut().find(|s| s.archive == archive.path()) else {
            return Ok(false);
        };
        let Files::Rar(files) = files else {
            self.archives
                .unpack_on(archive, member, &mut stream.others, each)?;
            return Ok(true);
        };
        let Some(program) = self.archives.unrar().filter(|_| member.size > 0) else {
            return Ok(false);
        };
        let _unchanged = open_unchanged(archive.path(), archive.stamp())?;
        stream.rar.password = self.archives.password(archive.path());
        stream.rar.next(&program, files, order, each)
    }
}

impl<O: FileOps> Enumerator for Extracting<O> {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        match locate(dir) {
            Some(_) => self.archives.enumerate(dir, sink),
            None => self.ops.enumerate(dir, sink),
        }
    }

    fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
        match locate(dir) {
            Some(_) => self.archives.stat(dir, name),
            None => self.ops.stat(dir, name),
        }
    }

    fn archive_of(&self, dir: &Path) -> Option<PathBuf> {
        self.archives.archive_of(dir)
    }

    fn prepare(&self, dir: &Path, go_on: &mut dyn FnMut(u8) -> bool) {
        self.archives.prepare(dir, go_on);
    }

    fn checksum(&self, path: &Path, go_on: &dyn Fn() -> bool) -> io::Result<Option<u32>> {
        self.archives.checksum(path, go_on)
    }

    fn inside_archive(&self, dir: &Path) -> Option<Inside> {
        self.archives.inside_archive(dir)
    }
}

/// The archive and place of an item in it; `None` also for the archive
/// itself, which is a file like any other.
fn within(path: &Path) -> Option<(PathBuf, PathBuf)> {
    locate(path).filter(|(_, inside)| !inside.as_os_str().is_empty())
}

fn read_only() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Files in an archive cannot be changed.",
    )
}

impl<O: FileOps> FileOps for Extracting<O> {
    fn copy_file(
        &self,
        source: &Path,
        staged: &Path,
        durable: bool,
        keep: Keep,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<Losses> {
        let Some((path, inside)) = within(source) else {
            return self.ops.copy_file(source, staged, durable, keep, progress);
        };
        let (archive, member, entry) = self.archives.find(&path, &inside)?;
        let mut file = File::create_new(staged)?;
        let mut crc = 0;
        let mut unpack = |file: &mut File, together: bool| {
            let mut done = 0;
            crc = 0;
            let mut each = |piece: &[u8]| {
                file.write_all(piece)?;
                crc = crc32(crc, piece);
                done += piece.len() as u64;
                if progress(done) {
                    Ok(())
                } else {
                    Err(io::Error::other("Stopped."))
                }
            };
            if together {
                return self.unpack_streamed(&archive, &member, &mut each);
            }
            self.archives.unpack(&archive, &member, &mut each)?;
            Ok(true)
        };
        if !unpack(&mut file, true)? {
            file.set_len(0)?;
            file.rewind()?;
            unpack(&mut file, false)?;
        }
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((source.to_path_buf(), crc));
        if durable {
            file.sync_all()?;
        }
        drop(file);
        self.ops.finish_unpacked(&path, staged, &entry)
    }

    fn flush(&self, path: &Path) -> io::Result<()> {
        self.ops.flush(path)
    }

    fn archived(&self, path: &Path) -> io::Result<Option<Stamp>> {
        let Some((archive, inside)) = within(path) else {
            return self.ops.archived(path);
        };
        let (_, _, entry) = self.archives.find(&archive, &inside)?;
        Ok(Some(Stamp::of(&entry)))
    }

    fn compare_archived(
        &self,
        source: &Path,
        copy: &Path,
        go_on: &dyn Fn() -> bool,
    ) -> io::Result<Option<bool>> {
        let Some((archive, inside)) = within(source) else {
            return self.ops.compare_archived(source, copy, go_on);
        };
        let (archive, member, _) = self.archives.find(&archive, &inside)?;
        let mut copy = File::open(copy)?;
        let mut theirs = Vec::new();
        // Unpacking it again could take long.
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner()).take();
        let written = last.filter(|(path, _)| path == source).map(|(_, crc)| crc);
        if let Some(right) = written.or_else(|| archive.crc_of(&member)) {
            let (mut crc, mut size) = (0, 0);
            loop {
                theirs.clear();
                (&mut copy).take(1024 * 1024).read_to_end(&mut theirs)?;
                if theirs.is_empty() {
                    return Ok(Some(size == member.size && crc == right));
                }
                if !go_on() {
                    return Err(io::Error::other("Stopped."));
                }
                crc = crc32(crc, &theirs);
                size += theirs.len() as u64;
            }
        }
        let mut same = true;
        self.archives
            .unpack(&archive, &member, &mut |piece| {
                theirs.clear();
                (&mut copy)
                    .take(piece.len() as u64)
                    .read_to_end(&mut theirs)?;
                same &= theirs == piece;
                if same && go_on() {
                    Ok(())
                } else {
                    Err(io::Error::other("Stopped."))
                }
            })
            .map(|_| Some(true))
            .or_else(|error| if same { Err(error) } else { Ok(Some(false)) })
    }

    /// Puts files of archives in the order they have there, so that many are
    /// unpacked in one go.
    fn arrange(&self, steps: &mut Vec<Step>) {
        let simple = |step: &Step| {
            matches!(
                step,
                Step::MakeFolder { .. } | Step::CopyFile { .. } | Step::FinishFolder { .. }
            )
        };
        if !steps.iter().all(simple) {
            return;
        }
        let mut archives: Vec<(PathBuf, Vec<u32>)> = Vec::new();
        let mut keys = Vec::with_capacity(steps.len());
        for (index, step) in steps.iter().enumerate() {
            let key = match step {
                Step::CopyFile { source, .. } => {
                    let found = within(source).and_then(|(path, inside)| {
                        let (_, member, _) = self.archives.find(&path, &inside).ok()?;
                        Some((path, member.order?))
                    });
                    match found {
                        Some((path, order)) => {
                            let known = archives.iter().position(|(p, _)| *p == path);
                            let at = known.unwrap_or_else(|| {
                                archives.push((path, Vec::new()));
                                archives.len() - 1
                            });
                            archives[at].1.push(order);
                            (2, at, order as usize)
                        }
                        None => (1, 0, index),
                    }
                }
                Step::FinishFolder { .. } => (3, 0, index),
                _ => (0, 0, index),
            };
            keys.push(key);
        }
        if archives.is_empty() {
            return;
        }
        let mut keyed: Vec<_> = keys.into_iter().zip(std::mem::take(steps)).collect();
        keyed.sort_by_key(|(key, _)| *key);
        steps.extend(keyed.into_iter().map(|(_, step)| step));
        *self.streams.lock().unwrap_or_else(|e| e.into_inner()) = archives
            .into_iter()
            .map(|(archive, wanted)| Streaming {
                rar: rar::Stream::new(archive.clone(), wanted),
                archive,
                others: Session::default(),
            })
            .collect();
    }

    fn finish_unpacked(&self, archive: &Path, target: &Path, entry: &Entry) -> io::Result<Losses> {
        self.ops.finish_unpacked(archive, target, entry)
    }

    fn take_after(&self, old: &Path, new: &Path) -> io::Result<Losses> {
        self.ops.take_after(old, new)
    }

    fn identity(&self, path: &Path) -> io::Result<(u32, Option<FileId>)> {
        match within(path) {
            Some(_) => Ok((1, None)),
            None => self.ops.identity(path),
        }
    }

    fn case_sensitive(&self, dir: &Path) -> bool {
        locate(dir).is_none() && self.ops.case_sensitive(dir)
    }

    fn hard_link(&self, existing: &Path, name: &Path) -> io::Result<()> {
        self.ops.hard_link(existing, name)
    }

    fn rename(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
        if within(source).is_some() {
            return Err(read_only());
        }
        self.ops.rename(source, target, replace)
    }

    fn copy_link(&self, source: &Path, target: &Path) -> io::Result<()> {
        self.ops.copy_link(source, target)
    }

    fn finish_folder(
        &self,
        source: &Path,
        target: &Path,
        modified: Option<SystemTime>,
        keep: Keep,
    ) -> io::Result<Losses> {
        let Some((path, inside)) = locate(source) else {
            return self.ops.finish_folder(source, target, modified, keep);
        };
        // The folder for a whole archive is new, not a copy of anything.
        let entry = self.archives.index(&path)?.entry(&inside);
        match entry.filter(|_| !inside.as_os_str().is_empty()) {
            Some(entry) => self.ops.finish_unpacked(&path, target, &entry),
            None => Ok(Losses::default()),
        }
    }

    fn set_protected(&self, path: &Path, on: bool) -> io::Result<bool> {
        if within(path).is_some() {
            return Err(read_only());
        }
        self.ops.set_protected(path, on)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if within(path).is_some() {
            return Err(read_only());
        }
        self.ops.remove_file(path)
    }

    fn remove_folder(&self, path: &Path) -> io::Result<()> {
        if locate(path).is_some() {
            return Err(read_only());
        }
        self.ops.remove_folder(path)
    }

    fn remove_link(&self, path: &Path) -> io::Result<()> {
        if within(path).is_some() {
            return Err(read_only());
        }
        self.ops.remove_link(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::zip::build::{Zip, spec};
    use crate::jobs::job::tests as job;
    use crate::jobs::job::{Answer, JobError, Report, Verify};
    use crate::jobs::plan::{
        Choice, Destination, Links, Operation, Plan, Planner, Reason, Request, Unpack,
    };
    use crate::panel::branch::BranchOptions;
    use crate::panel::loader::{Side, StdEnumerator, Waker};
    use crate::panel::navigator::{Command, Navigator};
    use crate::panel::{LoadState, Row};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    #[test]
    fn archives_are_found_by_name() {
        let split = |path: &str| -> Vec<String> {
            candidates(Path::new(path))
                .map(|(a, b)| format!("{}|{}", a.display(), b.display()).replace('\\', "/"))
                .collect()
        };
        assert_eq!(split("/d/a.zip"), ["/d/a.zip|"]);
        assert_eq!(split("/d/A.ZIP/x/y"), ["/d/A.ZIP|x/y"]);
        assert_eq!(
            split("/a.zip/b.zip/c"),
            ["/a.zip|b.zip/c", "/a.zip/b.zip|c"]
        );
        assert!(split("/d/.zip/a.zipx").is_empty());
        assert_eq!(split("/d/b.TAR.gz/x"), ["/d/b.TAR.gz|x"]);
        assert_eq!(split("/d/b.txt.gz"), ["/d/b.txt.gz|"]);
        assert!(split("/d/b.bz2/x").is_empty());
        for (name, folder) in [
            ("a.tar.gz", "a"),
            ("B.7Z", "B"),
            ("\u{130}.tgz", "\u{130}"),
            ("x", "x"),
        ] {
            assert_eq!(stem(name), folder);
        }
        assert!(can_change("a.zip".as_ref()) && !can_change("a.tar".as_ref()));
    }

    fn settle(nav: &mut Navigator, wake: &Receiver<()>, side: Side) {
        while *nav.panel(side).state() == LoadState::Loading {
            wake.recv_timeout(Duration::from_secs(10)).unwrap();
            nav.drain_results();
        }
    }

    fn rows(nav: &Navigator) -> String {
        let panel = nav.panel(Side::Left);
        let mut names: Vec<String> = (0..panel.row_count())
            .filter_map(|row| match panel.row(row)? {
                Row::Entry { entry, .. } => Some(entry.path().to_string_lossy().replace('\\', "/")),
                Row::Parent => None,
            })
            .collect();
        names.sort();
        names.join(" ")
    }

    #[test]
    fn a_panel_goes_into_an_archive_and_back() {
        let root =
            crate::testing::temp_root().join(format!("ferrum-archive-{}", std::process::id()));
        std::fs::create_dir_all(root.join("real.zip")).unwrap();
        std::fs::write(root.join("real.zip/file.txt"), "x").unwrap();
        let mut zip = Zip::default();
        zip.add(&spec("docs/read.txt", b"hello"))
            .add(&spec("docs/deep/more.txt", b"more"))
            .add(&spec("top.txt", b"top"))
            .add(&spec("inner.zip", b"PK"))
            .add(&spec("../evil", b"no"));
        std::fs::write(root.join("a.zip"), zip.finish()).unwrap();
        std::fs::write(root.join("bad.zip"), "nothing").unwrap();

        let (tx, wake) = channel();
        let tx = Mutex::new(tx);
        let waker: Waker = Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        });
        let archives = Arc::new(Archives::new(Arc::new(StdEnumerator), |_| None));
        let mut nav = Navigator::new(archives.clone(), None, waker);
        nav.navigate(Side::Left, root.clone(), Some("a.zip".into()));
        settle(&mut nav, &wake, Side::Left);
        assert!(!nav.panel(Side::Left).in_archive());
        nav.execute(Command::Open);
        assert!(
            nav.panel(Side::Left).in_archive(),
            "at once, not only when listed"
        );
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(rows(&nav), "docs inner.zip top.txt");
        assert_eq!(
            nav.panel(Side::Left).archive_note(),
            Some("NOT SHOWN: 1 with unsafe names")
        );
        nav.jump_to_prefix("docs", false);
        nav.execute(Command::Open);
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(rows(&nav), "deep read.txt");
        nav.jump_to_prefix("read", false);
        let effects = nav.execute(Command::Open);
        let path = root.join("a.zip").join("docs").join("read.txt");
        assert_eq!((effects.view.as_ref(), effects.launch), (Some(&path), None));
        assert!(archives.content(&path, &AtomicBool::new(false)).is_ok());
        assert!(
            archives
                .content(&root.join("a.zip/no"), &AtomicBool::new(false))
                .is_err()
        );

        nav.toggle_branch(BranchOptions::default());
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(rows(&nav), "deep/more.txt read.txt");
        assert!(nav.panel(Side::Left).in_archive());
        nav.toggle_branch(BranchOptions::default());
        settle(&mut nav, &wake, Side::Left);

        nav.execute(Command::GoParent);
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(nav.panel(Side::Left).cursor_name(), Some("docs".into()));
        // A new version of the archive is read again.
        zip.add(&spec("new.txt", b""));
        std::fs::write(root.join("a.zip"), zip.finish()).unwrap();
        nav.execute(Command::Refresh);
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(rows(&nav), "docs inner.zip new.txt top.txt");
        nav.execute(Command::GoParent);
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(nav.panel(Side::Left).cursor_name(), Some("a.zip".into()));
        assert!(!nav.panel(Side::Left).in_archive());

        // A folder with such a name is a folder.
        nav.navigate(Side::Left, root.join("real.zip"), None);
        settle(&mut nav, &wake, Side::Left);
        assert_eq!(rows(&nav), "file.txt");
        assert!(!nav.panel(Side::Left).in_archive());
        nav.navigate(Side::Left, root.join("bad.zip"), None);
        settle(&mut nav, &wake, Side::Left);
        let state = nav.panel(Side::Left).state().clone();
        assert!(matches!(state, LoadState::Failed(text) if text.contains("not a ZIP")));
        assert!(nav.panel(Side::Left).in_archive());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A folder for one test, with archives and a place to unpack to.
    struct Place {
        root: PathBuf,
        archives: Arc<Archives>,
    }

    impl Place {
        fn new(name: &str) -> Self {
            let root = crate::testing::temp_root()
                .join(format!("ferrum-extract-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("out")).unwrap();
            let time = |_| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
            Self {
                root,
                archives: Arc::new(Archives::new(Arc::new(StdEnumerator), time)),
            }
        }

        fn zip(&self, name: &str, members: &[(&str, &str)]) {
            let mut zip = Zip::default();
            for (name, text) in members {
                zip.add(&spec(name, text.as_bytes()));
            }
            std::fs::write(self.root.join(name), zip.finish()).unwrap();
        }

        fn ops(&self) -> Extracting<job::Ops> {
            Extracting::new(job::ops(|_, _| Ok(())), self.archives.clone())
        }

        fn plan(&self, folder: &str, names: &[&str], to: &str, unpack: Unpack) -> Plan {
            let request = Request {
                operation: Operation::Copy,
                folder: self.root.join(folder),
                names: names.iter().map(Into::into).collect(),
                keep_paths: false,
                destination: Destination::Folder(self.root.join(to)),
                links: Links::Keep,
                unpack,
                into: None,
                only: None,
                new_names: false,
            };
            let planner = Planner {
                enumerator: &self.ops(),
                same_volume: &|_, _| true,
                cancel: &AtomicBool::new(false),
            };
            planner.plan(&request).unwrap()
        }

        fn run(&self, plan: &Plan, answers: &[Answer]) -> Report {
            let steps = plan.steps(&self.ops()).unwrap();
            job::run_with(steps, self.ops(), Verify::Contents, answers)
        }

        /// Every file below `folder` with its text, and empty folders.
        fn tree(&self, folder: &str) -> String {
            fn add(dir: &Path, prefix: &str, out: &mut Vec<String>) {
                for item in std::fs::read_dir(dir).unwrap() {
                    let item = item.unwrap();
                    let name = format!("{prefix}{}", item.file_name().to_string_lossy());
                    if item.path().is_dir() {
                        let before = out.len();
                        add(&item.path(), &format!("{name}/"), out);
                        if out.len() == before {
                            out.push(format!("{name}/"));
                        }
                    } else {
                        let text = std::fs::read_to_string(item.path()).unwrap();
                        out.push(format!("{name}={text}"));
                    }
                }
            }
            let mut out = Vec::new();
            add(&self.root.join(folder), "", &mut out);
            out.sort();
            out.join(" ")
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn reasons(plan: &Plan) -> Vec<(String, Reason)> {
        let mut all: Vec<_> = plan
            .refused()
            .iter()
            .map(|r| {
                let name = r.path.file_name().unwrap().to_string_lossy();
                (name.into_owned(), r.reason.clone())
            })
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    #[test]
    fn files_and_folders_come_out_of_an_archive() {
        let p = Place::new("tree");
        p.zip(
            "a.zip",
            &[
                ("d/x.txt", "x"),
                ("d/in/y.txt", ""),
                ("d/none/", ""),
                ("top.txt", "top"),
            ],
        );
        std::fs::create_dir_all(p.root.join("out/d")).unwrap();
        std::fs::write(p.root.join("out/d/x.txt"), "old").unwrap();
        let mut plan = p.plan("a.zip", &["d", "top.txt"], "out", Unpack::No);
        assert_eq!(plan.conflicts().count(), 1);
        plan.decide_all(Choice::KeepBoth);
        let report = p.run(&plan, &[]);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(
            p.tree("out"),
            "d/in/y.txt= d/none/ d/x (2).txt=x d/x.txt=old top.txt=top"
        );
        let time = std::fs::metadata(p.root.join("out/top.txt"))
            .unwrap()
            .modified();
        let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(time.unwrap(), expected);
        let below = p.plan("a.zip/d", &["in"], "out/new", Unpack::No);
        assert!(p.run(&below, &[]).is_clean());
        assert_eq!(p.tree("out/new"), "in/y.txt=");
    }

    #[test]
    fn whole_archives_unpack_apart_or_together() {
        let p = Place::new("whole");
        p.zip("a.zip", &[("same.txt", "a"), ("d/x.txt", "x")]);
        p.zip("b.zip", &[("same.txt", "b")]);
        std::fs::write(p.root.join("bad.zip"), "nothing").unwrap();
        std::fs::write(p.root.join("note.txt"), "text").unwrap();
        let names = ["a.zip", "b.zip", "bad.zip", "note.txt"];
        for (unpack, to, tree) in [
            (
                Unpack::OwnFolder,
                "out/own",
                "a/d/x.txt=x a/same.txt=a b/same.txt=b",
            ),
            (Unpack::Contents, "out/all", "d/x.txt=x same.txt=a"),
        ] {
            let plan = p.plan("", &names, to, unpack);
            let refused = reasons(&plan);
            let is = |name: &str| refused.iter().find(|r| r.0 == name).map(|r| &r.1);
            assert!(matches!(is("bad.zip"), Some(Reason::Unreadable(_))));
            assert_eq!(is("note.txt"), Some(&Reason::NotAnArchive));
            let second = (unpack == Unpack::Contents).then_some(&Reason::SameTarget);
            assert_eq!(is("same.txt"), second);
            assert!(p.run(&plan, &[]).is_clean());
            assert_eq!(p.tree(to), tree);
        }
    }

    #[test]
    fn links_and_unusable_names_stay_in_the_archive() {
        let p = Place::new("names");
        let mut zip = Zip::default();
        let mut link = spec("d/link", b"../../elsewhere");
        (link.host, link.external) = (3, 0xA1FF_0000);
        zip.add(&link);
        for name in [
            "d/con.txt",
            "d/what?.txt",
            "d/dot.",
            "nul",
            "d/good.txt",
            "../up.txt",
        ] {
            zip.add(&spec(name, b"x"));
        }
        std::fs::write(p.root.join("a.zip"), zip.finish()).unwrap();
        for (folder, name, unpack, to) in [
            ("", "a.zip", Unpack::OwnFolder, "out/1"),
            ("", "a.zip", Unpack::Contents, "out/2"),
        ] {
            let plan = p.plan(folder, &[name], to, unpack);
            let bad = |name: &str| (name.to_owned(), Reason::BadName);
            assert_eq!(
                reasons(&plan),
                [
                    (
                        "a.zip".to_owned(),
                        Reason::Hidden("1 with unsafe names".to_owned())
                    ),
                    bad("con.txt"),
                    bad("dot."),
                    ("link".to_owned(), Reason::LinkInArchive),
                    bad("nul"),
                    bad("what?.txt"),
                ]
            );
            assert!(p.run(&plan, &[]).is_clean());
        }
        assert_eq!(p.tree("out"), "1/a/d/good.txt=x 2/d/good.txt=x");
        let plan = p.plan("a.zip/d", &["link"], "out", Unpack::No);
        assert_eq!(reasons(&plan)[0].1, Reason::LinkInArchive);
    }

    #[test]
    fn an_archive_is_not_replaced_by_what_it_holds() {
        let p = Place::new("itself");
        p.zip(
            "a.zip",
            &[("a.zip", "inner"), ("a/a.zip", "inner"), ("a/b.txt", "b")],
        );
        let before = std::fs::read(p.root.join("a.zip")).unwrap();
        let plan = p.plan("", &["a.zip"], "", Unpack::Contents);
        assert_eq!(
            reasons(&plan),
            [("a.zip".to_owned(), Reason::OverItsParent)]
        );
        // Unpacked into the folder above, "a" merges with the one it is in.
        std::fs::create_dir(p.root.join("a")).unwrap();
        std::fs::rename(p.root.join("a.zip"), p.root.join("a/a.zip")).unwrap();
        let plan = p.plan("a", &["a.zip"], "", Unpack::Contents);
        let refused = reasons(&plan);
        assert_eq!(refused, [("a.zip".to_owned(), Reason::OverItsParent)]);
        assert_eq!(plan.conflicts().count(), 0);
        assert!(p.run(&plan, &[]).is_clean());
        assert_eq!(std::fs::read(p.root.join("a/a.zip")).unwrap(), before);
        assert!(p.root.join("a/b.txt").exists());
    }

    #[test]
    fn damaged_and_changed_archives_leave_nothing_behind() {
        let p = Place::new("damaged");
        let mut zip = Zip::default();
        let mut stored = spec("bad.txt", b"contents");
        stored.method = 0;
        zip.add(&stored).add(&spec("good.txt", b"good"));
        let mut bytes = zip.finish();
        let at = bytes.windows(8).position(|w| w == b"contents").unwrap();
        bytes[at] ^= 1;
        std::fs::write(p.root.join("a.zip"), bytes).unwrap();
        let names = ["bad.txt", "good.txt"];
        let plan = p.plan("a.zip", &names, "out", Unpack::No);
        let report = p.run(&plan, &[Answer::Retry, Answer::Skip]);
        assert!(
            report.details().contains("checksum"),
            "{}",
            report.details()
        );
        assert!(report.leftovers.is_empty());
        assert_eq!(p.tree("out"), "good.txt=good");

        p.zip("b.zip", &[("bad.txt", "1"), ("good.txt", "22")]);
        let plan = p.plan("b.zip", &names, "out/b", Unpack::No);
        p.zip("b.zip", &[("bad.txt", "other size")]);
        let report = p.run(&plan, &[Answer::Skip, Answer::Skip]);
        let errors: Vec<_> = report.failed.into_iter().map(|f| f.error).collect();
        assert_eq!(errors, [JobError::SourceChanged, JobError::SourceGone]);
        assert_eq!(p.tree("out/b"), "");
    }

    #[test]
    fn claimed_sizes_do_not_overflow() {
        let p = Place::new("sizes");
        let mut zip = Zip::default();
        for name in ["1", "2"] {
            // ZIP64: 0xFFFFFFFF in the index, the size in a field.
            let mut field = vec![1, 0, 8, 0];
            field.extend((u64::MAX - 1).to_le_bytes());
            let mut huge = spec(name, b"x");
            huge.extra = &field;
            let at = zip.index.len();
            zip.add(&huge);
            zip.index[at + 24..at + 28].fill(0xFF);
        }
        std::fs::write(p.root.join("a.zip"), zip.finish()).unwrap();
        let plan = p.plan("a.zip", &["1", "2"], "out", Unpack::No);
        assert_eq!(plan.steps(&p.ops()).unwrap().totals.bytes, u64::MAX);
        let report = p.run(&plan, &[Answer::Skip, Answer::Skip]);
        assert_eq!(report.failed.len(), 2);
        assert_eq!(p.tree("out"), "");
    }
}
