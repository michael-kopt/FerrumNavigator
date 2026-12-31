//! Planning a copy or move before anything is written.
//!
//! [`Planner::plan`] only reads: it walks the sources, compares them with
//! what is at the destination, and returns a [`Plan`]. The plan lists what
//! was refused (copies onto or into themselves, sources that are gone,
//! folders that cannot be read) and every conflict that needs a decision.
//! Only when all conflicts are decided does [`Plan::steps`] turn it into
//! the ordered [`Step`]s a job runs.
//!
//! Rules:
//! - Two folders with the same name merge. A file over a file is a conflict.
//!   Anything else of a different kind can only be skipped or kept beside
//!   the existing item, so a file never replaces a folder or a link.
//! - Junctions and symbolic links are items of their own. They are never
//!   followed, neither in the source nor at the destination; only the
//!   destination folder the user chose may itself be reached through one.
//! - A move within a volume is one rename per item, whatever a folder
//!   holds. Folders are walked only to merge, or to cross volumes.
//! - Items in an archive are copied out like any others, but its links are
//!   left out, as are names that Windows cannot have. A whole archive is
//!   unpacked as if it were a folder (see [`Unpack`]).
//! - Files carry a [`Stamp`] of the source, and of the target they may
//!   replace, so the job can tell when either changed after planning.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use crate::jobs::fileops::name_problem;
use crate::panel::entry::Entry;
use crate::panel::loader::Enumerator;
use crate::panel::location::resolve_input;
use crate::panel::mask::Mask;
use crate::remote::device;
use crate::remote::device::Shown;
use crate::remote::servers::{self, Odd};

/// Folders nested deeper than this are refused; real trees stay far below.
const MAX_DEPTH: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Copy,
    Move,
}

/// What to do with junctions and symbolic links found in the sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Links {
    /// Make the same link at the destination.
    #[default]
    Keep,
    /// Leave them out. Links inside a folder that moves by a single rename
    /// still move with it.
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// Into this folder, under the same names.
    Folder(PathBuf),
    /// To exactly this path; one source only.
    As(PathBuf),
}

/// Reads a typed destination, relative to `folder` where the sources are.
/// An existing folder, a trailing separator, or several sources mean "into
/// this folder"; otherwise a single source gets the typed name.
pub fn destination(folder: &Path, names: &[OsString], typed: &str) -> Result<Destination, String> {
    destination_from(folder, folder, names, typed)
}

/// The same for a typed path relative to `base`, which need not be where the
/// sources are.
pub fn destination_from(
    base: &Path,
    folder: &Path,
    names: &[OsString],
    typed: &str,
) -> Result<Destination, String> {
    let path = resolve_input(Some(base), typed)
        .ok_or_else(|| "Type where to copy or move to.".to_owned())?;
    let into = typed.trim().trim_matches('"').trim().ends_with(['\\', '/']);
    let single = match names {
        [one] if !into => Some(folder.join(one)),
        _ => None,
    };
    let result = match (&single, kind_at(&path)?) {
        // The source itself, perhaps in other case: a rename, not "into".
        (Some(source), _) if folded(source) == folded(&path) => Destination::As(path),
        (_, Some(NodeKind::Folder)) => Destination::Folder(path),
        (Some(_), _) => Destination::As(path),
        (None, None) => Destination::Folder(path),
        (None, Some(_)) => return Err(format!("{} is not a folder.", path.shown())),
    };
    let (parent, name) = match &result {
        Destination::Folder(path) => (path.as_path(), None),
        Destination::As(path) => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => (parent, Some(name)),
            _ => return Err(format!("{} is not available.", path.shown())),
        },
    };
    if let Some(problem) = name.and_then(|n| name_problem(&n.to_string_lossy())) {
        return Err(problem);
    }
    missing_folders(parent)?;
    Ok(result)
}

/// The deepest folder that holds all of `paths`, and their paths below it.
/// `None` for whole drives and items of different drives.
pub fn common_folder(paths: &[PathBuf]) -> Option<(PathBuf, Vec<OsString>)> {
    let mut folder = paths.first()?.parent()?;
    while !paths.iter().all(|p| p != folder && p.starts_with(folder)) {
        folder = folder.parent()?;
    }
    let names = paths
        .iter()
        .filter_map(|p| Some(p.strip_prefix(folder).ok()?.as_os_str().to_owned()))
        .collect();
    Some((folder.to_path_buf(), names))
}

/// Folder or file at `path`, following links.
fn kind_at(path: &Path) -> Result<Option<NodeKind>, String> {
    if device::is_on(path) {
        let there = device::stat(path).map_err(|error| format!("{}: {error}", path.shown()))?;
        return Ok(there.map(|entry| match entry.is_dir() {
            true => NodeKind::Folder,
            false => NodeKind::File,
        }));
    }
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(NodeKind::Folder)),
        Ok(_) => Ok(Some(NodeKind::File)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::InvalidFilename
                    | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(format!("{}: {error}", path.shown())),
    }
}

/// The folders that must be made for `folder` to exist, outermost first.
fn missing_folders(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let mut missing = Vec::new();
    for ancestor in folder.ancestors() {
        match kind_at(ancestor)? {
            Some(NodeKind::Folder) => {
                missing.reverse();
                return Ok(missing);
            }
            Some(_) => return Err(format!("{} is not a folder.", ancestor.shown())),
            None => {
                if let Some(problem) = ancestor
                    .file_name()
                    .and_then(|name| name_problem(&name.to_string_lossy()))
                {
                    return Err(problem);
                }
                missing.push(ancestor.to_path_buf());
            }
        }
    }
    Err(format!("{} is not available.", folder.shown()))
}

/// Whether the sources are archives to unpack, rather than to copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unpack {
    #[default]
    No,
    /// Each into a folder with the archive's name.
    OwnFolder,
    /// What they hold goes directly into the destination.
    Contents,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub operation: Operation,
    /// The folder the sources are in.
    pub folder: PathBuf,
    /// Names in that folder, or paths below it (from a branch view).
    pub names: Vec<OsString>,
    /// Items from below the folder keep their paths at the destination.
    /// Otherwise all go directly into it.
    pub keep_paths: bool,
    pub destination: Destination,
    pub links: Links,
    pub unpack: Unpack,
    /// The archive that the destination is, or is in. It may not exist yet.
    pub into: Option<PathBuf>,
    /// Only files that this mask keeps, and the folders they are in.
    pub only: Option<Mask>,
    /// Files from a server whose names cannot be used here get others.
    pub new_names: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Folder,
    /// A junction, mounted folder or symbolic link.
    Link,
}

/// Size and time of a file, to notice that it changed after planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Stamp {
    pub fn of(entry: &Entry) -> Self {
        Self {
            size: entry.size(),
            modified: entry.modified(),
        }
    }
}

/// The decision on one conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Replace the existing file. Files only.
    Overwrite,
    /// Replace it when the source is newer, otherwise skip. Files only.
    OverwriteOlder,
    /// Replace it when the source is larger, otherwise skip. Files only.
    OverwriteSmaller,
    /// Replace it when the source is smaller, otherwise skip. Files only.
    OverwriteLarger,
    Skip,
    /// Give the incoming item a free name such as `report (2).pdf`.
    KeepBoth,
}

/// What to do with files that are already there, chosen beforehand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overwrite {
    #[default]
    Ask,
    All,
    Skip,
    Older,
    Smaller,
    Larger,
    KeepBoth,
}

impl Overwrite {
    /// With their names in the settings file, and as shown.
    pub const ALL: [(Overwrite, &str, &str); 7] = [
        (Overwrite::Ask, "ask", "Ask user"),
        (Overwrite::All, "overwrite", "Overwrite all"),
        (Overwrite::Skip, "skip", "Skip all"),
        (Overwrite::Older, "older", "Overwrite all older"),
        (Overwrite::Smaller, "smaller", "Overwrite all smaller"),
        (Overwrite::Larger, "larger", "Overwrite all larger"),
        (Overwrite::KeepBoth, "rename", "Keep both, rename the copy"),
    ];

    pub fn choice(self) -> Option<Choice> {
        Some(match self {
            Overwrite::Ask => return None,
            Overwrite::All => Choice::Overwrite,
            Overwrite::Skip => Choice::Skip,
            Overwrite::Older => Choice::OverwriteOlder,
            Overwrite::Smaller => Choice::OverwriteSmaller,
            Overwrite::Larger => Choice::OverwriteLarger,
            Overwrite::KeepBoth => Choice::KeepBoth,
        })
    }
}

/// Something with the wanted name is already there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// For [`Plan::decide`].
    pub id: usize,
    pub source: PathBuf,
    pub target: PathBuf,
    pub incoming: (NodeKind, Stamp),
    pub existing: (NodeKind, Stamp),
}

impl Conflict {
    /// Only a file may replace a file.
    pub fn can_overwrite(&self) -> bool {
        self.incoming.0 == NodeKind::File && self.existing.0 == NodeKind::File
    }
}

/// An item the plan leaves out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub path: PathBuf,
    pub reason: Reason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// Not a plain name inside the source folder.
    BadName,
    /// The source is no longer there.
    Gone,
    /// Source and target are the same item.
    OntoItself,
    /// The destination is inside the folder being copied or moved.
    IntoItself,
    /// The target is a folder that contains the source.
    OverItsParent,
    /// Two sources would get the same name.
    SameTarget,
    TooDeep,
    /// What a link in an archive leads to is up to whoever made it.
    LinkInArchive,
    LinkIntoArchive,
    LinkToDevice,
    LinkToServer,
    /// Followed, it might lead around in a circle.
    LinkToFolder,
    BrokenLink,
    /// A device, a pipe or a socket.
    Special,
    /// An archive cannot be packed into itself.
    ArchiveItself,
    NotAnArchive,
    /// Parts of an archive that its index leaves out, and why.
    Hidden(String),
    Unreadable(String),
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Reason::BadName => "the name cannot be used",
            Reason::Gone => "it no longer exists",
            Reason::OntoItself => "source and destination are the same",
            Reason::IntoItself => "a folder cannot go into itself",
            Reason::OverItsParent => "it would replace the folder it is in",
            Reason::SameTarget => "another item gets the same name",
            Reason::TooDeep => "its folders are nested too deeply",
            Reason::LinkInArchive => "links in archives are not unpacked",
            Reason::LinkIntoArchive => "links are not packed",
            Reason::LinkToDevice => "the device cannot have links",
            Reason::LinkToServer => "links are not copied to servers",
            Reason::LinkToFolder => "it is a link to a folder: open it and copy what is in it",
            Reason::BrokenLink => "it is a link that leads nowhere",
            Reason::Special => "it is a device or a pipe, not a file",
            Reason::ArchiveItself => "it is the archive being written",
            Reason::NotAnArchive => "it is not an archive that can be opened",
            Reason::Hidden(what) => return write!(f, "not everything in it: {what}"),
            Reason::Unreadable(error) => return write!(f, "cannot be read: {error}"),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    Cancelled,
    /// The destination cannot be used at all.
    Destination(String),
}

/// One thing for a job to do. A job runs them in order; when one fails, the
/// steps for other items stay valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    MakeFolder {
        /// The folder it copies; `None` for a missing destination folder.
        source: Option<PathBuf>,
        target: PathBuf,
    },
    CopyFile {
        source: PathBuf,
        target: PathBuf,
        stamp: Stamp,
        /// The file the user agreed to replace. `None`: nothing may be there.
        replace: Option<Stamp>,
        /// For a move: remove the source once the copy is safely in place.
        remove_source: bool,
    },
    CopyLink {
        source: PathBuf,
        target: PathBuf,
        remove_source: bool,
    },
    /// Moves within the volume, a folder with everything in it.
    Rename {
        source: PathBuf,
        target: PathBuf,
        kind: NodeKind,
        /// `None` for folders and links.
        stamp: Option<Stamp>,
        replace: Option<Stamp>,
    },
    /// The contents are in: copy the folder's times and attributes.
    FinishFolder { source: PathBuf, target: PathBuf },
    /// Remove a moved folder, only if it is empty by now.
    RemoveFolder { source: PathBuf },
    /// Move to the Recycle Bin, a folder with everything in it, but only if
    /// it still is what the user agreed to delete.
    Recycle {
        target: PathBuf,
        kind: NodeKind,
        /// Matters for files only.
        stamp: Stamp,
        /// Everything in the folder, by the path below it.
        inside: Vec<Inside>,
    },
}

impl Step {
    /// What it works on, where that goes (empty: nowhere), and its size.
    pub fn paths(&self) -> (&Path, &Path, u64) {
        let nowhere = Path::new("");
        match self {
            Step::CopyFile {
                source,
                target,
                stamp,
                ..
            } => (source, target, stamp.size),
            Step::CopyLink { source, target, .. }
            | Step::Rename { source, target, .. }
            | Step::FinishFolder { source, target } => (source, target, 0),
            Step::RemoveFolder { source } => (source, nowhere, 0),
            Step::MakeFolder { source, target } => (source.as_ref().unwrap_or(target), target, 0),
            Step::Recycle { target, .. } => (target, nowhere, 0),
        }
    }

    /// How many of [`Totals::items`] it deals with.
    pub fn items(&self) -> u64 {
        match self {
            Step::CopyFile { .. } | Step::CopyLink { .. } | Step::Rename { .. } => 1,
            Step::Recycle { inside, .. } => 1 + inside.len() as u64,
            _ => 0,
        }
    }
}

/// Something in a folder to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inside {
    pub path: PathBuf,
    pub kind: NodeKind,
    pub stamp: Stamp,
}

/// What a job is about to do, for progress and the summary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub folders: u64,
    pub links: u64,
    /// Items moved by a rename; a folder counts once.
    pub renames: u64,
    /// Bytes to copy; also the free space needed at the destination.
    pub bytes: u64,
    /// Conflicts resolved by leaving the item out.
    pub skipped: u64,
    /// Items moved to the Recycle Bin, with those in folders.
    pub recycled: u64,
}

impl Totals {
    /// What a progress display counts. Folders are not in it: they are made
    /// on the way.
    pub fn items(&self) -> u64 {
        self.files + self.links + self.renames + self.recycled
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Steps {
    pub steps: Vec<Step>,
    pub totals: Totals,
}

#[derive(Debug)]
struct Node {
    parent: Option<usize>,
    name: OsString,
    target_name: OsString,
    kind: NodeKind,
    stamp: Stamp,
    existing: Option<(NodeKind, Stamp)>,
    choice: Option<Choice>,
    /// Moves by one rename; its contents were not looked at.
    whole: bool,
    /// Something inside was refused, so a move must leave the folder.
    incomplete: bool,
    /// The folder itself was refused after it was added.
    left_out: bool,
    children: Vec<usize>,
}

impl Node {
    fn merges(&self) -> bool {
        self.kind == NodeKind::Folder
            && self
                .existing
                .is_some_and(|(kind, _)| kind == NodeKind::Folder)
    }

    fn conflicts(&self) -> bool {
        self.existing.is_some() && !self.merges() && !self.left_out
    }

    fn can_overwrite(&self) -> bool {
        self.kind == NodeKind::File
            && self
                .existing
                .is_some_and(|(kind, _)| kind == NodeKind::File)
    }
}

/// A checked copy or move. See the module documentation.
#[derive(Debug)]
pub struct Plan {
    operation: Operation,
    folder: PathBuf,
    target: PathBuf,
    missing: Vec<PathBuf>,
    nodes: Vec<Node>,
    roots: Vec<usize>,
    refused: Vec<Refusal>,
    /// Whether [`Request::new_names`] could help.
    names_can_change: bool,
}

/// Case-folded components, for comparing paths the way Windows does.
fn folded(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| fold_name(c.as_os_str()))
        .collect()
}

/// The same where two places are compared. Servers tell `a` from `A`, but for
/// their own names.
fn compared(path: &Path, exact: bool) -> Vec<String> {
    match exact {
        false => folded(path),
        true => path
            .components()
            .map(|part| match part {
                Component::Normal(name) => name.to_string_lossy().into_owned(),
                other => fold_name(other.as_os_str()),
            })
            .collect(),
    }
}

fn fold_name(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

/// The path with links, short names and substituted drives resolved, as far
/// as it exists.
fn real_path(path: &Path) -> PathBuf {
    if device::is_on(path) {
        return path.to_path_buf();
    }
    for ancestor in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(ancestor) {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
                _ => real,
            };
        }
    }
    path.to_path_buf()
}

pub(crate) fn kind_of(dir: &Path, entry: &Entry) -> io::Result<NodeKind> {
    if device::abilities(dir).like_unix {
        // A link to a file is like that file, and no other can be made.
        return Ok(match servers::odd(entry) {
            Some(_) => NodeKind::Link,
            None if entry.is_dir() => NodeKind::Folder,
            None => NodeKind::File,
        });
    }
    // Not every reparse point is a link: cloud and deduplicated files have
    // one too, and read like ordinary files.
    if entry.attributes().reparse_point
        && std::fs::symlink_metadata(dir.join(entry.name()))?
            .file_type()
            .is_symlink()
    {
        Ok(NodeKind::Link)
    } else if entry.is_dir() {
        Ok(NodeKind::Folder)
    } else {
        Ok(NodeKind::File)
    }
}

/// The kind of an item that may be in an archive.
fn kind_in(archive: Option<&Path>, dir: &Path, entry: &Entry) -> io::Result<NodeKind> {
    Ok(match archive {
        None => kind_of(dir, entry)?,
        Some(_) if entry.attributes().reparse_point => NodeKind::Link,
        Some(_) if entry.is_dir() => NodeKind::Folder,
        Some(_) => NodeKind::File,
    })
}

fn usable(name: &OsStr) -> bool {
    name_problem(&name.to_string_lossy()).is_none()
}

/// The folder an archive unpacks into: its name without the extension.
fn own_folder(archive: &Path) -> PathBuf {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let stem = crate::archive::stem(&name);
    match stem.trim_end_matches(['.', ' ']) {
        "" => archive.to_path_buf(),
        stem => archive.with_file_name(stem),
    }
}

/// Reads the disk for a plan. Runs on a worker thread: listing can be slow.
pub struct Planner<'a> {
    pub enumerator: &'a dyn Enumerator,
    /// Whether two existing folders are on one volume, so that a rename can
    /// move between them.
    pub same_volume: &'a dyn Fn(&Path, &Path) -> bool,
    pub cancel: &'a AtomicBool,
}

impl std::fmt::Debug for Planner<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Planner").finish_non_exhaustive()
    }
}

/// What stays the same for the walk of one source.
#[derive(Clone, Copy)]
struct Walk<'a> {
    links: Links,
    /// The archive the items are in.
    archive: Option<&'a Path>,
    /// The chosen item is that archive itself.
    unpack: bool,
    /// The archive they go into.
    into: Option<&'a Path>,
    /// The items are, or will be, on a device that is no drive.
    from_device: bool,
    to_device: bool,
    from_server: bool,
    to_server: bool,
    new_names: bool,
    /// Items that need no merging move by a rename.
    rename: bool,
    only: Option<&'a Mask>,
}

impl Walk<'_> {
    /// Whether an item can have this name at the destination.
    fn takes(&self, name: &OsStr) -> bool {
        let fits = match (self.archive, self.from_device) {
            (None, false) => true,
            // Within one server.
            (None, true) if self.to_server => true,
            (None, true) if self.from_server => servers::fits_here(name),
            _ => usable(name),
        };
        fits && (self.into.is_none() || name.to_str().is_some())
    }

    /// Whether the mask lets an item through.
    fn wants(&self, name: &OsStr, kind: NodeKind) -> bool {
        let folder = kind == NodeKind::Folder;
        self.only
            .is_none_or(|mask| mask.keeps(&name.to_string_lossy(), folder))
    }

    /// Whether the user wants links to be left out, and this is one.
    fn skips(&self, entry: &Entry, kind: NodeKind) -> bool {
        self.links == Links::Skip
            && match self.from_server {
                true => entry.attributes().reparse_point,
                false => kind == NodeKind::Link,
            }
    }

    /// Why a link stays behind, where it does.
    fn no_link(&self, entry: &Entry) -> Option<Reason> {
        if self.from_server && self.to_server && self.rename {
            // A rename there moves the link itself.
            return None;
        }
        if self.from_server {
            return servers::odd(entry).map(|odd| match odd {
                Odd::LinkToFolder => Reason::LinkToFolder,
                Odd::BrokenLink => Reason::BrokenLink,
                Odd::Special => Reason::Special,
            });
        }
        let from = self.archive.map(|_| Reason::LinkInArchive);
        from.or(self.into.map(|_| Reason::LinkIntoArchive))
            .or(self.to_server.then_some(Reason::LinkToServer))
            .or(self.to_device.then_some(Reason::LinkToDevice))
    }

    /// How names at the destination are compared. Servers tell `a` from `A`.
    fn key(&self, name: &OsStr) -> String {
        match self.to_server {
            true => name.to_string_lossy().into_owned(),
            false => fold_name(name),
        }
    }
}

/// Where one of the chosen items comes from and goes to.
struct Root<'a> {
    /// Below the plan's folder.
    name: &'a Path,
    /// Below the plan's target.
    target: PathBuf,
    /// The folder node it goes under, when it keeps its path.
    parent: Option<usize>,
    /// Whether the target's folder is there, so that something can be in
    /// the way.
    look: bool,
}

impl Planner<'_> {
    /// Like [`missing_folders`] for `folder` in `archive`, which is itself
    /// among them when it is new.
    pub(crate) fn missing_in(&self, archive: &Path, folder: &Path) -> Result<Vec<PathBuf>, String> {
        let parent = archive.parent().unwrap_or(archive);
        if kind_at(parent)? != Some(NodeKind::Folder) {
            return Err(format!("The folder {} does not exist.", parent.shown()));
        }
        let mut path = archive.to_path_buf();
        let mut there = match kind_at(archive)? {
            Some(NodeKind::File) => true,
            Some(_) => return Err(format!("{} is a folder.", archive.shown())),
            None => false,
        };
        let failed = |error: io::Error| format!("{}: {error}", archive.shown());
        if there {
            // Any question shows whether the archive can be read.
            self.enumerator
                .stat(archive, OsStr::new("?"))
                .map_err(failed)?;
        }
        let mut missing = Vec::new();
        let names = [archive.file_name().unwrap_or_default()];
        let inside = folder.strip_prefix(archive).unwrap_or(Path::new(""));
        for (index, name) in names.into_iter().chain(inside.iter()).enumerate() {
            if index > 0 {
                there = there
                    && match self.enumerator.stat(&path, name).map_err(failed)? {
                        Some(entry) if entry.is_dir() => true,
                        Some(_) => {
                            let file = path.join(name);
                            return Err(format!("{} is not a folder.", file.shown()));
                        }
                        None => false,
                    };
                path.push(name);
            }
            if !there {
                if let Some(problem) = name_problem(&name.to_string_lossy()) {
                    return Err(problem);
                }
                missing.push(path.clone());
            }
        }
        Ok(missing)
    }

    /// Why files cannot go straight from or to a device that is no drive.
    fn no_way_for_device(&self, request: &Request, target: &Path) -> Option<String> {
        let ends = [&*request.folder, target];
        let mut ends = ends.into_iter().chain(request.into.as_deref());
        let on_server = ends.any(|end| device::abilities(end).far);
        let why = self.no_way_to_device(request, target)?;
        Some(match on_server {
            true => why.replace("a device", "a server"),
            false => why.to_owned(),
        })
    }

    fn no_way_to_device(&self, request: &Request, target: &Path) -> Option<&'static str> {
        if request.operation == Operation::Move
            && device::is_kept(&request.folder)
            && (request.into.is_some() || !device::is_kept(target))
        {
            return Some(
                "Files cannot be moved away from a linked phone, because Windows lets only \
                 Explorer delete files there. Copy them, and delete them in Explorer.",
            );
        }
        let (from, to) = (device::is_on(&request.folder), device::is_on(target));
        if request.into.as_deref().is_some_and(device::is_on) {
            return Some(
                "Archives cannot be made or changed on a device. Pack to a folder on this \
                 computer, and copy the archive.",
            );
        }
        if from && request.into.is_some() {
            return Some(
                "Files on a device cannot go straight into an archive. Copy them to a folder on \
                 this computer first.",
            );
        }
        if !to {
            return None;
        }
        if device::is_root(target) && device::abilities(target).only_storages {
            return Some(device::ONLY_STORAGES);
        }
        if request.unpack != Unpack::No || self.enumerator.archive_of(&request.folder).is_some() {
            return Some(
                "Files in an archive cannot go straight to a device. Copy them to a folder on \
                 this computer first.",
            );
        }
        if device::abilities(&request.folder).passes_on && device::abilities(target).passes_on {
            return None;
        }
        if from
            && (device::abilities(&request.folder).passes_on || device::abilities(target).passes_on)
        {
            return Some(
                "Files cannot go straight from a phone to a server, or back. Copy them to a \
                 folder on this computer first.",
            );
        }
        let renames =
            request.operation == Operation::Move && folded(&request.folder) == folded(target);
        (from && !renames).then_some(
            "Files cannot go straight from one place on a device to another. Copy them to a \
             folder on this computer first.",
        )
    }

    pub fn plan(&self, request: &Request) -> Result<Plan, PlanError> {
        // This may take long, but can be stopped, unlike what follows.
        let mut go_on = |_| !self.cancel.load(Ordering::Relaxed);
        self.enumerator.prepare(&request.folder, &mut go_on);
        if request.unpack != Unpack::No {
            for name in &request.names {
                let path = request.folder.join(name);
                self.enumerator.prepare(&path, &mut go_on);
            }
        }
        self.check_cancel()?;
        let (target, new_name) = match &request.destination {
            Destination::Folder(path) => (path.clone(), None),
            Destination::As(path) => match (path.parent(), path.file_name(), &request.names[..]) {
                (Some(parent), Some(name), [_]) => (parent.to_path_buf(), Some(name.to_owned())),
                _ => {
                    return Err(PlanError::Destination(format!(
                        "{} cannot be the destination.",
                        path.shown()
                    )));
                }
            },
        };
        if let Some(why) = self.no_way_for_device(request, &target) {
            return Err(PlanError::Destination(why));
        }
        let target_folder = target.clone();
        let missing = match &request.into {
            Some(_) if self.enumerator.archive_of(&request.folder).is_some() => Err(
                "Files in an archive cannot go straight into another one. Copy them to a \
                     folder first."
                    .to_owned(),
            ),
            Some(archive) => self.missing_in(archive, &target),
            None => missing_folders(&target),
        }
        .map_err(PlanError::Destination)?;
        let existing_part = missing
            .first()
            .and_then(|first| first.parent())
            .unwrap_or(&target)
            .to_path_buf();
        let to_server = device::abilities(&target).like_unix;
        let exact = to_server && device::abilities(&request.folder).like_unix;
        let real_folder = compared(&real_path(&request.folder), exact);
        let real_target = compared(&real_path(&target), exact);
        let mut plan = Plan {
            operation: request.operation,
            folder: request.folder.clone(),
            target,
            missing,
            nodes: Vec::new(),
            roots: Vec::new(),
            refused: Vec::new(),
            names_can_change: device::abilities(&request.folder).like_unix && !request.new_names,
        };
        let mut taken = HashSet::new();
        // By source folder: one below may be another volume, mounted there.
        let mut renames: HashMap<PathBuf, bool> = HashMap::new();
        let mut passages = HashMap::new();
        let mut archives: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
        let contents = request.unpack == Unpack::Contents;
        if request.unpack != Unpack::No {
            for name in &request.names {
                let path = request.folder.join(name);
                if let Some(note) = self.enumerator.inside_archive(&path).and_then(|i| i.note) {
                    let what = note.trim_start_matches("NOT SHOWN: ").to_owned();
                    let reason = Reason::Hidden(what);
                    plan.refused.push(Refusal { path, reason });
                }
            }
        }
        let mut inside = Vec::new();
        if contents {
            for name in &request.names {
                let archive = request.folder.join(name);
                let listed = match self.enumerator.archive_of(&archive) {
                    Some(_) => self
                        .list(&archive)?
                        .map_err(|error| Reason::Unreadable(error.to_string())),
                    None => Err(Reason::NotAnArchive),
                };
                match listed {
                    Ok(entries) => {
                        inside.extend(
                            entries
                                .iter()
                                .map(|e| Path::new(name).join(e.name()).into_os_string()),
                        );
                    }
                    Err(reason) => plan.refused.push(Refusal {
                        path: archive,
                        reason,
                    }),
                }
            }
        }
        let names = if contents { &inside } else { &request.names };
        let keep_paths = request.keep_paths && !contents;
        let below = |name: &Path| match (keep_paths, name.file_name()) {
            (false, Some(last)) => PathBuf::from(last),
            _ => name.to_path_buf(),
        };
        // Names that are given up only for an item that can have them.
        let natural: HashSet<Vec<String>> = match request.new_names {
            true => names
                .iter()
                .map(Path::new)
                .filter(|name| name.file_name().is_some_and(servers::fits_here))
                .map(|name| folded(&below(name)))
                .collect(),
            false => HashSet::new(),
        };
        for name in names {
            self.check_cancel()?;
            let source = request.folder.join(name);
            let name = Path::new(name);
            let from = name.parent().unwrap_or(Path::new(""));
            let unpack = request.unpack == Unpack::OwnFolder;
            let place = if unpack { Path::new(name) } else { from };
            let archive = archives
                .entry(place.to_path_buf())
                .or_insert_with(|| self.enumerator.archive_of(&request.folder.join(place)));
            let walk = Walk {
                links: request.links,
                archive: archive.as_deref(),
                unpack,
                into: request.into.as_deref(),
                from_device: device::is_on(&request.folder),
                to_device: device::is_on(&target_folder),
                from_server: device::abilities(&request.folder).like_unix,
                to_server: device::abilities(&target_folder).like_unix,
                new_names: request.new_names && device::abilities(&request.folder).like_unix,
                only: request.only.as_ref(),
                rename: request.operation == Operation::Move
                    && request.into.is_none()
                    && *renames.entry(from.to_path_buf()).or_insert_with(|| {
                        (self.same_volume)(&request.folder.join(from), &existing_part)
                    }),
            };
            let plain = |path: &Path| {
                let mut parts = path.components();
                parts.next().is_some()
                    && path.components().all(|c| matches!(c, Component::Normal(_)))
            };
            let mut own = unpack.then(|| own_folder(name));
            if let (true, None, Some(last)) = (walk.new_names, &new_name, name.file_name()) {
                let to = below(name);
                if !walk.takes(last) || taken.contains(&folded(&to)) {
                    let other = other_name(last, &mut |other| {
                        let other = folded(&to.with_file_name(other));
                        !natural.contains(&other) && !taken.contains(&other)
                    });
                    own = Some(name.with_file_name(other));
                }
            }
            let place = if !plain(name) {
                Err(Reason::BadName)
            } else if keep_paths && new_name.is_none() {
                self.passage(&mut plan, &mut passages, &walk, from)
                    .map(|(parent, look)| Root {
                        name,
                        target: own.unwrap_or_else(|| name.to_path_buf()),
                        parent,
                        look,
                    })
            } else {
                Ok(Root {
                    name,
                    target: new_name
                        .as_deref()
                        .or(own.as_deref().unwrap_or(name).file_name())
                        .map(PathBuf::from)
                        .unwrap_or_default(),
                    parent: None,
                    look: plan.missing.is_empty(),
                })
            };
            let target_name = place.as_ref().map(|p| p.target.clone()).unwrap_or_default();
            let parent = place.as_ref().ok().and_then(|p| p.parent);
            let added = place
                .and_then(|place| self.check_root(&plan, &walk, &place, &real_folder, &real_target))
                .and_then(|node| {
                    if taken.insert(compared(&target_name, to_server)) {
                        Ok(node)
                    } else {
                        Err(Reason::SameTarget)
                    }
                });
            match added {
                Ok(Some(node)) => {
                    let id = plan.nodes.len();
                    plan.nodes.push(node);
                    match parent {
                        Some(parent) => plan.nodes[parent].children.push(id),
                        None => plan.roots.push(id),
                    }
                    let target = plan.target.join(&target_name);
                    self.walk(&mut plan, &walk, id, &source, &target, 1)?;
                }
                Ok(None) => {}
                Err(reason) => plan.refused.push(Refusal {
                    path: source,
                    reason,
                }),
            }
        }
        if request.only.as_ref().is_some_and(Mask::limits_files) {
            plan.drop_empty_folders();
        }
        // Folders on the way to items that were then refused.
        let unused: HashSet<usize> = passages.values().filter_map(|&(id, _)| id).collect();
        let unused: HashSet<usize> = unused
            .iter()
            .copied()
            .filter(|&id| !plan.leads_somewhere(id, &unused))
            .collect();
        plan.roots.retain(|id| !unused.contains(id));
        for node in &mut plan.nodes {
            node.children.retain(|id| !unused.contains(id));
        }
        for &id in &unused {
            // Its own conflict no longer matters either.
            plan.nodes[id].left_out = true;
        }
        Ok(plan)
    }

    /// The node for folder `path` below the plan's folder, which is not
    /// itself an item but on the way to one; made, with those above it, when
    /// needed. Also whether something may already be inside its target.
    /// A move leaves such a folder where it is.
    fn passage(
        &self,
        plan: &mut Plan,
        known: &mut Passages,
        walk: &Walk,
        path: &Path,
    ) -> Result<(Option<usize>, bool), Reason> {
        let (Some(above), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok((None, plan.missing.is_empty()));
        };
        if let Some(&found) = known.get(path) {
            return Ok(found);
        }
        let (parent, look) = self.passage(plan, known, walk, above)?;
        let unreadable = |error: io::Error| Reason::Unreadable(error.to_string());
        let source_dir = plan.folder.join(above);
        let entry = self
            .enumerator
            .stat(&source_dir, name)
            .map_err(unreadable)?
            .ok_or(Reason::Gone)?;
        if kind_in(walk.archive, &source_dir, &entry).map_err(unreadable)? != NodeKind::Folder {
            return Err(Reason::Gone);
        }
        if !walk.takes(name) {
            return Err(Reason::BadName);
        }
        let target_dir = plan.target.join(above);
        let mut existing = None;
        if look
            && let Some(there) = self
                .enumerator
                .stat(&target_dir, name)
                .map_err(unreadable)?
        {
            let kind = kind_in(walk.into, &target_dir, &there).map_err(unreadable)?;
            existing = Some((kind, Stamp::of(&there)));
        }
        let mut node = self.node(None, parent, &entry, NodeKind::Folder, name, name, existing);
        node.incomplete = true;
        let look = node.merges();
        let id = plan.nodes.len();
        plan.nodes.push(node);
        match parent {
            Some(parent) => plan.nodes[parent].children.push(id),
            None => plan.roots.push(id),
        }
        known.insert(path.to_path_buf(), (Some(id), look));
        Ok((Some(id), look))
    }

    fn check_cancel(&self) -> Result<(), PlanError> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(PlanError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Checks one of the chosen items. `None`: it is left out, being a link
    /// or not of the wanted type.
    fn check_root(
        &self,
        plan: &Plan,
        walk: &Walk,
        place: &Root,
        real_folder: &[String],
        real_target: &[String],
    ) -> Result<Option<Node>, Reason> {
        let parts = |path: &Path| {
            let name = path.file_name().ok_or(Reason::BadName)?.to_owned();
            Ok((path.parent().unwrap_or(Path::new("")).to_path_buf(), name))
        };
        let (from, name) = parts(place.name)?;
        let (into, target_name) = parts(&place.target)?;
        let (from, into) = (plan.folder.join(from), plan.target.join(into));
        let unreadable = |error: io::Error| Reason::Unreadable(error.to_string());
        let entry = self
            .enumerator
            .stat(&from, &name)
            .map_err(unreadable)?
            .ok_or(Reason::Gone)?;
        let kind = if walk.unpack {
            walk.archive.ok_or(Reason::NotAnArchive)?;
            NodeKind::Folder
        } else {
            kind_in(walk.archive, &from, &entry).map_err(unreadable)?
        };
        if !walk.takes(&target_name) {
            return Err(Reason::BadName);
        }

        let exact = walk.from_server && walk.to_server;
        let within = |folder: &[String], path: &Path| [folder, &compared(path, exact)].concat();
        let source = within(real_folder, place.name);
        let target = within(real_target, &place.target);
        let same = source == target;
        // Changing only the case of a name is a rename like any other.
        let recase = same && plan.operation == Operation::Move && name != target_name;
        if same && !recase {
            return Err(Reason::OntoItself);
        }
        if kind == NodeKind::Folder && real_target.starts_with(&source) {
            return Err(Reason::IntoItself);
        }
        if walk.into.is_some() && real_target.starts_with(&source) {
            return Err(Reason::ArchiveItself);
        }
        // Out of an archive, folders on its own path merge like any other.
        let over = match walk.archive {
            Some(archive) => folded(&real_path(archive)) == target,
            None => source.starts_with(&target),
        };
        if !same && over {
            return Err(Reason::OverItsParent);
        }
        if walk.skips(&entry, kind) || !walk.wants(&name, kind) {
            return Ok(None);
        }
        if let (NodeKind::Link, Some(reason)) = (kind, walk.no_link(&entry)) {
            return Err(reason);
        }
        let mut existing = None;
        if !recase
            && place.look
            && let Some(there) = self
                .enumerator
                .stat(&into, &target_name)
                .map_err(unreadable)?
        {
            let there_kind = kind_in(walk.into, &into, &there).map_err(unreadable)?;
            // Also when one of them was reached by a short (8.3) name.
            if kind != NodeKind::Link
                && there_kind != NodeKind::Link
                && compared(&real_path(&from.join(&name)), exact)
                    == compared(&real_path(&into.join(&target_name)), exact)
            {
                return Err(Reason::OntoItself);
            }
            existing = Some((there_kind, Stamp::of(&there)));
        }
        Ok(Some(self.node(
            Some(walk),
            place.parent,
            &entry,
            kind,
            // Under a folder node the path is there already.
            if place.parent.is_some() {
                &name
            } else {
                place.name.as_os_str()
            },
            &target_name,
            existing,
        )))
    }

    /// Without `walk` a folder that itself never moves.
    #[expect(clippy::too_many_arguments, reason = "all of them describe the node")]
    fn node(
        &self,
        walk: Option<&Walk>,
        parent: Option<usize>,
        entry: &Entry,
        kind: NodeKind,
        name: &OsStr,
        target_name: &OsStr,
        existing: Option<(NodeKind, Stamp)>,
    ) -> Node {
        let mut node = Node {
            parent,
            name: name.to_owned(),
            target_name: target_name.to_owned(),
            kind,
            stamp: Stamp::of(entry),
            existing,
            choice: None,
            whole: false,
            incomplete: false,
            left_out: false,
            children: Vec::new(),
        };
        // A mask has to look into folders.
        let whole = |w: &Walk| w.rename && (w.only.is_none() || kind != NodeKind::Folder);
        node.whole = walk.is_some_and(whole) && !node.merges();
        node
    }

    fn list(&self, dir: &Path) -> Result<io::Result<Vec<Entry>>, PlanError> {
        let mut entries = Vec::new();
        let listed = self.enumerator.enumerate(dir, &mut |entry| {
            entries.push(entry);
            if self.cancel.load(Ordering::Relaxed) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        self.check_cancel()?;
        Ok(listed.map(|()| entries))
    }

    /// Adds what is inside folder `id`.
    fn walk(
        &self,
        plan: &mut Plan,
        walk: &Walk,
        id: usize,
        source: &Path,
        target: &Path,
        depth: usize,
    ) -> Result<(), PlanError> {
        if plan.nodes[id].kind != NodeKind::Folder || plan.nodes[id].whole {
            return Ok(());
        }
        self.check_cancel()?;
        let refuse = |plan: &mut Plan, path: PathBuf, reason: Reason| {
            plan.nodes[id].incomplete = true;
            plan.refused.push(Refusal { path, reason });
        };
        if depth > MAX_DEPTH {
            plan.nodes[id].left_out = true;
            refuse(plan, source.to_path_buf(), Reason::TooDeep);
            return Ok(());
        }
        let mut entries = match self.list(source)? {
            Ok(entries) => entries,
            Err(error) => {
                plan.nodes[id].left_out = true;
                let reason = Reason::Unreadable(error.to_string());
                refuse(plan, source.to_path_buf(), reason);
                return Ok(());
            }
        };
        // One listing instead of a lookup per file.
        let mut there: HashMap<String, Entry> = HashMap::new();
        if plan.nodes[id].merges() {
            match self.list(target)? {
                Ok(entries) => {
                    there.extend(entries.into_iter().map(|e| (walk.key(e.name()), e)));
                }
                Err(error) => {
                    // Conflicts would go unseen: leave the folder alone.
                    plan.nodes[id].left_out = true;
                    let reason = Reason::Unreadable(error.to_string());
                    refuse(plan, target.to_path_buf(), reason);
                    return Ok(());
                }
            }
        }
        // Unpacking must not replace the archive it reads.
        let archive = walk
            .archive
            .filter(|_| !there.is_empty())
            .map(|archive| folded(&real_path(archive)));
        let mut taken = HashSet::new();
        let mut natural = HashSet::new();
        if walk.new_names {
            // The same item has to get the same name the next time.
            entries.sort_by(|a, b| a.name().cmp(b.name()));
            let fitting = entries.iter().filter(|e| walk.takes(e.name()));
            natural.extend(fitting.map(|e| fold_name(e.name())));
        }
        for entry in entries {
            let name = entry.name();
            let path = source.join(name);
            let mut target_name = name.to_owned();
            if walk.new_names && (!walk.takes(name) || taken.contains(&walk.key(name))) {
                target_name = other_name(name, &mut |other| {
                    let other = fold_name(other);
                    !natural.contains(&other) && !taken.contains(&other)
                });
            }
            let target_name = &*target_name;
            if !walk.takes(target_name) {
                refuse(plan, path, Reason::BadName);
                continue;
            }
            // Possible in folders with case-sensitive names.
            if !taken.insert(walk.key(target_name)) {
                refuse(plan, path, Reason::SameTarget);
                continue;
            }
            let kinds = kind_in(walk.archive, source, &entry).and_then(|kind| {
                let existing = match there.get(&walk.key(target_name)) {
                    Some(e) => Some((kind_in(walk.into, target, e)?, Stamp::of(e))),
                    None => None,
                };
                Ok((kind, existing))
            });
            let (kind, existing) = match kinds {
                Ok(kinds) => kinds,
                Err(error) => {
                    refuse(plan, path, Reason::Unreadable(error.to_string()));
                    continue;
                }
            };
            if walk.skips(&entry, kind) || !walk.wants(name, kind) {
                plan.nodes[id].incomplete = true;
                continue;
            }
            if let (NodeKind::Link, Some(reason)) = (kind, walk.no_link(&entry)) {
                refuse(plan, path, reason);
                continue;
            }
            if let (Some(archive), Some(_)) = (&archive, existing)
                && archive.last() == Some(&fold_name(name))
                && *archive == folded(&real_path(&target.join(name)))
            {
                refuse(plan, path, Reason::OverItsParent);
                continue;
            }
            let child = plan.nodes.len();
            plan.nodes.push(self.node(
                Some(walk),
                Some(id),
                &entry,
                kind,
                name,
                target_name,
                existing,
            ));
            plan.nodes[id].children.push(child);
            self.walk(
                plan,
                walk,
                child,
                &path,
                &target.join(target_name),
                depth + 1,
            )?;
        }
        Ok(())
    }
}

/// Folder nodes by path, and whether to look into their targets.
type Passages = HashMap<PathBuf, (Option<usize>, bool)>;

impl Plan {
    /// Whether folder node `id`, one of `passages`, leads to an item.
    fn leads_somewhere(&self, id: usize, passages: &HashSet<usize>) -> bool {
        self.nodes[id]
            .children
            .iter()
            .any(|&child| !passages.contains(&child) || self.leads_somewhere(child, passages))
    }

    /// Leaves out folders without a file of the wanted type. A move leaves
    /// them, and so what they are in, where they are.
    fn drop_empty_folders(&mut self) {
        // Children come after their parents.
        for id in (0..self.nodes.len()).rev() {
            let nodes = &self.nodes;
            let left_out: Vec<usize> = nodes[id]
                .children
                .iter()
                .copied()
                .filter(|&child| nodes[child].left_out)
                .collect();
            let node = &mut self.nodes[id];
            if !left_out.is_empty() {
                node.incomplete = true;
                node.children.retain(|child| !left_out.contains(child));
            }
            node.left_out |= node.kind == NodeKind::Folder && node.children.is_empty();
        }
        let nodes = &self.nodes;
        self.roots.retain(|&id| !nodes[id].left_out);
    }

    /// Whether items were refused because others get the same name.
    pub fn has_same_names(&self) -> bool {
        self.refused.iter().any(|r| r.reason == Reason::SameTarget)
    }

    /// Whether items were refused that could have another name.
    pub fn has_odd_names(&self) -> bool {
        let is_odd = |r: &Refusal| matches!(r.reason, Reason::BadName | Reason::SameTarget);
        self.names_can_change && self.refused.iter().any(is_odd)
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    /// The folder the items go into; it may not exist yet.
    pub fn target(&self) -> &Path {
        &self.target
    }

    /// What is left out, to show before starting.
    pub fn refused(&self) -> &[Refusal] {
        &self.refused
    }

    /// Whether there is nothing to do.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    fn path_of(&self, id: usize, base: &Path, name: impl Fn(&Node) -> &OsStr) -> PathBuf {
        let mut names = Vec::new();
        let mut next = Some(id);
        while let Some(id) = next {
            names.push(name(&self.nodes[id]));
            next = self.nodes[id].parent;
        }
        let mut path = base.to_path_buf();
        path.extend(names.into_iter().rev());
        path
    }

    /// Conflicts still waiting for a decision, in the order they were found.
    pub fn conflicts(&self) -> impl Iterator<Item = Conflict> + '_ {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.conflicts() && node.choice.is_none())
            .filter_map(|(id, node)| {
                Some(Conflict {
                    id,
                    source: self.path_of(id, &self.folder, |n| &n.name),
                    target: self.path_of(id, &self.target, |n| &n.target_name),
                    incoming: (node.kind, node.stamp),
                    existing: node.existing?,
                })
            })
    }

    /// Decides one conflict. `false` when the choice is not possible there:
    /// only a file can replace a file.
    pub fn decide(&mut self, id: usize, choice: Choice) -> bool {
        let Some(node) = self.nodes.get_mut(id).filter(|n| n.conflicts()) else {
            return false;
        };
        if !matches!(choice, Choice::Skip | Choice::KeepBoth) && !node.can_overwrite() {
            return false;
        }
        node.choice = Some(choice);
        true
    }

    /// Applies `choice` to every open conflict that allows it; returns how
    /// many are still open.
    pub fn decide_all(&mut self, choice: Choice) -> usize {
        for id in 0..self.nodes.len() {
            if self.nodes[id].choice.is_none() {
                self.decide(id, choice);
            }
        }
        self.conflicts().count()
    }

    /// The steps, in order. Fails when a conflict is undecided, or when a
    /// free name for "keep both" cannot be looked up.
    pub fn steps(&self, enumerator: &dyn Enumerator) -> io::Result<Steps> {
        let open = self.conflicts().count();
        if open > 0 {
            return Err(io::Error::other(format!("{open} conflicts are undecided")));
        }
        let mut out = Steps::default();
        if self.roots.is_empty() {
            return Ok(out);
        }
        for folder in &self.missing {
            out.totals.folders += 1;
            out.steps.push(Step::MakeFolder {
                source: None,
                target: folder.clone(),
            });
        }
        self.emit(
            &self.roots,
            &self.folder,
            &self.target,
            enumerator,
            &mut out,
        )?;
        Ok(out)
    }

    /// Adds the steps for siblings; returns whether all of them, with their
    /// contents, are dealt with.
    fn emit(
        &self,
        ids: &[usize],
        source_dir: &Path,
        target_dir: &Path,
        enumerator: &dyn Enumerator,
        out: &mut Steps,
    ) -> io::Result<bool> {
        let mut taken: HashSet<String> = ids
            .iter()
            .map(|&id| fold_name(&self.nodes[id].target_name))
            .collect();
        let moving = self.operation == Operation::Move;
        let mut complete = true;
        for &id in ids {
            let node = &self.nodes[id];
            if node.left_out {
                complete = false;
                continue;
            }
            let source = source_dir.join(&node.name);
            let mut target = target_dir.join(&node.target_name);
            let mut replace = None;
            if let (true, Some((_, there))) = (node.conflicts(), node.existing) {
                let newer = matches!(
                    (node.stamp.modified, there.modified),
                    (Some(ours), Some(theirs)) if ours > theirs
                );
                match node.choice {
                    Some(Choice::Overwrite) => replace = Some(there),
                    Some(Choice::OverwriteOlder) if newer => replace = Some(there),
                    Some(Choice::OverwriteSmaller) if there.size < node.stamp.size => {
                        replace = Some(there);
                    }
                    Some(Choice::OverwriteLarger) if there.size > node.stamp.size => {
                        replace = Some(there);
                    }
                    Some(Choice::KeepBoth) => {
                        let name = free_name(node, target_dir, &mut taken, enumerator)?;
                        target = target_dir.join(name);
                    }
                    _ => {
                        out.totals.skipped += 1;
                        complete = false;
                        continue;
                    }
                }
            }
            if node.whole {
                out.totals.renames += 1;
                out.steps.push(Step::Rename {
                    source,
                    target,
                    kind: node.kind,
                    stamp: (node.kind == NodeKind::File).then_some(node.stamp),
                    replace,
                });
                continue;
            }
            match node.kind {
                NodeKind::File => {
                    out.totals.files += 1;
                    // An archive may claim any size.
                    out.totals.bytes = out.totals.bytes.saturating_add(node.stamp.size);
                    out.steps.push(Step::CopyFile {
                        source,
                        target,
                        stamp: node.stamp,
                        replace,
                        remove_source: moving,
                    });
                }
                NodeKind::Link => {
                    out.totals.links += 1;
                    out.steps.push(Step::CopyLink {
                        source,
                        target,
                        remove_source: moving,
                    });
                }
                NodeKind::Folder => {
                    let merges = node.merges();
                    if !merges {
                        out.totals.folders += 1;
                        out.steps.push(Step::MakeFolder {
                            source: Some(source.clone()),
                            target: target.clone(),
                        });
                    }
                    let all = self.emit(&node.children, &source, &target, enumerator, out)?;
                    // An existing folder keeps its own times and attributes.
                    if !merges {
                        out.steps.push(Step::FinishFolder {
                            source: source.clone(),
                            target,
                        });
                    }
                    if !all || node.incomplete {
                        complete = false;
                    } else if moving {
                        out.steps.push(Step::RemoveFolder { source });
                    }
                }
            }
        }
        Ok(complete)
    }
}

/// `report (2).pdf`, or the next number that neither the folder nor another
/// planned item uses.
fn free_name(
    node: &Node,
    dir: &Path,
    taken: &mut HashSet<String>,
    enumerator: &dyn Enumerator,
) -> io::Result<OsString> {
    let mut number = 2u32;
    loop {
        let name = numbered(&node.target_name, node.kind, number);
        if !taken.contains(&fold_name(&name)) && enumerator.stat(dir, &name)?.is_none() {
            taken.insert(fold_name(&name));
            return Ok(name);
        }
        number += 1;
    }
}

/// `name` with a number before its extension.
fn numbered(name: &OsStr, kind: NodeKind, number: u32) -> OsString {
    let whole = Path::new(name);
    let (stem, extension) = match (kind, whole.file_stem(), whole.extension()) {
        (NodeKind::File, Some(stem), Some(extension)) => (stem, Some(extension)),
        _ => (name, None),
    };
    let mut name = stem.to_owned();
    name.push(format!(" ({number})"));
    if let Some(extension) = extension {
        name.push(".");
        name.push(extension);
    }
    name
}

/// A name for a file from a server that cannot keep its own.
fn other_name(name: &OsStr, is_free: &mut dyn FnMut(&OsStr) -> bool) -> OsString {
    let plain = OsString::from(servers::name_here(name));
    if is_free(&plain) {
        return plain;
    }
    let mut number = 2;
    loop {
        let name = numbered(&plain, NodeKind::File, number);
        if is_free(&name) {
            return name;
        }
        number += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::loader::StdEnumerator;
    use std::fs;
    use std::time::Duration;

    /// A folder for one test, removed afterwards.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = crate::testing::temp_root()
                .join(format!("ferrum-plan-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::create_dir_all(dir.join("dst")).unwrap();
            Self(dir)
        }

        /// Makes files (`a\b.txt`, holding their own path) and folders (`a\`).
        fn make(&self, items: &[&str]) -> &Self {
            for item in items {
                let path = self.0.join(item);
                if item.ends_with('\\') {
                    fs::create_dir_all(path).unwrap();
                } else {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, item).unwrap();
                }
            }
            self
        }

        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }

        /// Steps as text, with paths relative to the test folder.
        fn show(&self, steps: &Steps) -> Vec<String> {
            let rel = |p: &Path| p.strip_prefix(&self.0).unwrap().shown();
            steps
                .steps
                .iter()
                .map(|step| match step {
                    Step::MakeFolder { target, .. } => format!("make {}", rel(target)),
                    Step::CopyFile {
                        source,
                        target,
                        replace,
                        remove_source,
                        ..
                    } => format!(
                        "copy {} > {}{}{}",
                        rel(source),
                        rel(target),
                        if replace.is_some() { " replace" } else { "" },
                        if *remove_source { " remove" } else { "" }
                    ),
                    Step::CopyLink { source, target, .. } => {
                        format!("link {} > {}", rel(source), rel(target))
                    }
                    Step::Rename {
                        source,
                        target,
                        replace,
                        ..
                    } => format!(
                        "rename {} > {}{}",
                        rel(source),
                        rel(target),
                        if replace.is_some() { " replace" } else { "" }
                    ),
                    Step::FinishFolder { target, .. } => format!("finish {}", rel(target)),
                    Step::RemoveFolder { source } => format!("rmdir {}", rel(source)),
                    Step::Recycle { target, .. } => format!("recycle {}", rel(target)),
                })
                .collect()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn nothing_is_moved_away_from_a_linked_phone() {
        let root = crate::testing::temp_root().join(format!("kept-{}", std::process::id()));
        let phone = root.join("Phone");
        std::fs::create_dir_all(phone.join("DCIM")).unwrap();
        std::fs::write(phone.join("a.txt"), "a").unwrap();
        crate::remote::device::keep(phone.clone());
        assert!(crate::remote::device::is_kept(
            &root.join("PHONE").join("DCIM")
        ));
        assert!(!crate::remote::device::is_kept(&root.join("Phone 2")));
        let plan = |operation, to: PathBuf| {
            let to = Destination::Folder(to);
            Planner {
                enumerator: &StdEnumerator,
                same_volume: &|_, _| true,
                cancel: &AtomicBool::new(false),
            }
            .plan(&request(operation, phone.clone(), &["a.txt"], to))
        };
        assert!(plan(Operation::Copy, root.clone()).is_ok());
        assert!(plan(Operation::Move, phone.join("DCIM")).is_ok());
        let refused = plan(Operation::Move, root.clone());
        assert!(
            matches!(refused, Err(PlanError::Destination(why)) if why.contains("linked phone"))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn request(operation: Operation, folder: PathBuf, names: &[&str], to: Destination) -> Request {
        Request {
            operation,
            folder,
            names: names.iter().map(OsString::from).collect(),
            keep_paths: false,
            destination: to,
            links: Links::Keep,
            unpack: Unpack::No,
            into: None,
            only: None,
            new_names: false,
        }
    }

    fn plan_on(same_volume: bool, request: &Request) -> Plan {
        Planner {
            enumerator: &StdEnumerator,
            same_volume: &|_, _| same_volume,
            cancel: &AtomicBool::new(false),
        }
        .plan(request)
        .unwrap()
    }

    fn reasons(plan: &Plan) -> Vec<Reason> {
        plan.refused().iter().map(|r| r.reason.clone()).collect()
    }

    use Destination::{As, Folder};
    use Operation::{Copy, Move};

    #[test]
    fn takes_only_files_of_a_type() {
        let t = Temp::new("only");
        t.make(&[
            "src\\a\\one.txt",
            "src\\a\\two.log",
            "src\\b\\three.log",
            "src\\four.txt",
            "src\\five.log",
            "src\\c\\six.txt",
        ]);
        let names = ["a", "b", "c", "four.txt", "five.log"];
        let mut wanted = request(Copy, t.at("src"), &names, Folder(t.at("to")));
        wanted.only = Some(Mask::parse("*.txt"));
        let steps = |request: &Request| {
            let plan = plan_on(true, request);
            assert!(plan.refused().is_empty());
            let steps = plan.steps(&StdEnumerator).unwrap();
            (t.show(&steps), steps.totals.items())
        };
        let (copy, count) = steps(&wanted);
        assert_eq!(
            copy,
            [
                "make to",
                "make to\\a",
                "copy src\\a\\one.txt > to\\a\\one.txt",
                "finish to\\a",
                "make to\\c",
                "copy src\\c\\six.txt > to\\c\\six.txt",
                "finish to\\c",
                "copy src\\four.txt > to\\four.txt",
            ]
        );
        assert_eq!(count, 3);
        // What stays keeps its folder; an emptied one goes.
        wanted.operation = Move;
        let (moved, _) = steps(&wanted);
        assert!(!moved.iter().any(|s| s == "rmdir src\\a"), "{moved:?}");
        assert!(moved.iter().any(|s| s == "rmdir src\\c"), "{moved:?}");
        assert!(!moved.iter().any(|s| s.contains(".log")), "{moved:?}");
        wanted.only = Some(Mask::parse("*.none"));
        assert!(plan_on(true, &wanted).is_empty());
        // Excluding leaves the rest, with folders that end up empty.
        wanted.operation = Copy;
        wanted.only = Some(Mask::parse("|*.log"));
        assert!(steps(&wanted).0.iter().any(|s| s == "make to\\b"));
    }

    #[test]
    fn overwrites_by_size() {
        let t = Temp::new("by-size");
        t.make(&[
            "src\\big.txt",
            "src\\small.txt",
            "to\\big.txt",
            "to\\small.txt",
        ]);
        std::fs::write(t.at("src\\big.txt"), "longer than the other one, for sure").unwrap();
        std::fs::write(t.at("to\\small.txt"), "longer than the other one, for sure").unwrap();
        let names = ["big.txt", "small.txt"];
        let request = request(Copy, t.at("src"), &names, Folder(t.at("to")));
        for (rule, copied) in [(Overwrite::Smaller, "big"), (Overwrite::Larger, "small")] {
            let mut plan = plan_on(true, &request);
            assert_eq!(plan.decide_all(rule.choice().unwrap()), 0);
            let steps = plan.steps(&StdEnumerator).unwrap();
            assert_eq!(steps.steps.len(), 1);
            assert!(t.show(&steps)[0].contains(copied));
        }
    }

    #[test]
    fn copies_a_tree_with_folders_before_and_after_their_contents() {
        let t = Temp::new("tree");
        t.make(&["src\\a\\one.txt", "src\\a\\sub\\two.txt", "src\\b.txt"]);
        let plan = plan_on(
            true,
            &request(
                Copy,
                t.at("src"),
                &["a", "b.txt"],
                Folder(t.at("new\\deep")),
            ),
        );
        assert!(plan.refused().is_empty());
        let steps = plan.steps(&StdEnumerator).unwrap();
        assert_eq!(
            t.show(&steps),
            [
                "make new",
                "make new\\deep",
                "make new\\deep\\a",
                "copy src\\a\\one.txt > new\\deep\\a\\one.txt",
                "make new\\deep\\a\\sub",
                "copy src\\a\\sub\\two.txt > new\\deep\\a\\sub\\two.txt",
                "finish new\\deep\\a\\sub",
                "finish new\\deep\\a",
                "copy src\\b.txt > new\\deep\\b.txt",
            ]
        );
        assert_eq!((steps.totals.files, steps.totals.folders), (3, 4));
        assert_eq!(steps.totals.bytes, 13 + 17 + 9);
        assert!(!t.at("new").exists(), "planning must not write");
    }

    #[test]
    fn items_of_several_folders_go_flat_or_keep_their_paths() {
        let t = Temp::new("branch");
        t.make(&[
            "src\\f.txt",
            "src\\a\\f.txt",
            "src\\a\\b\\f.txt",
            "src\\a\\b\\only.txt",
            "dst\\a\\f.txt",
        ]);
        let names = [
            "f.txt",
            "a\\f.txt",
            "a\\b\\f.txt",
            "a\\b\\only.txt",
            "a\\gone\\x",
        ];
        let mut request = request(Copy, t.at("src"), &names, Folder(t.at("dst")));
        let plan = plan_on(true, &request);
        assert!(plan.has_same_names());
        assert_eq!(
            reasons(&plan),
            [Reason::SameTarget, Reason::SameTarget, Reason::Gone]
        );
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            [
                "copy src\\f.txt > dst\\f.txt",
                "copy src\\a\\b\\only.txt > dst\\only.txt"
            ]
        );

        request.keep_paths = true;
        let mut plan = plan_on(true, &request);
        assert_eq!(reasons(&plan), [Reason::Gone]);
        let conflicts: Vec<_> = plan.conflicts().map(|c| c.target).collect();
        assert_eq!(conflicts, [t.at("dst\\a\\f.txt")]);
        assert_eq!(plan.decide_all(Choice::Skip), 0);
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            [
                "copy src\\f.txt > dst\\f.txt",
                "make dst\\a\\b",
                "copy src\\a\\b\\f.txt > dst\\a\\b\\f.txt",
                "copy src\\a\\b\\only.txt > dst\\a\\b\\only.txt",
                "finish dst\\a\\b",
            ]
        );
    }

    #[test]
    fn a_move_that_keeps_paths_leaves_the_folders() {
        let t = Temp::new("branch-move");
        t.make(&["src\\a\\b\\f.txt", "src\\a\\rest.txt", "src\\c\\gone.txt"]);
        let mut request = request(
            Move,
            t.at("src"),
            &["a\\b\\f.txt", "c\\d\\x.txt", "..\\src\\a\\rest.txt"],
            Folder(t.at("new")),
        );
        request.keep_paths = true;
        let plan = plan_on(true, &request);
        assert_eq!(reasons(&plan), [Reason::Gone, Reason::BadName]);
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            [
                "make new",
                "make new\\a",
                "make new\\a\\b",
                "rename src\\a\\b\\f.txt > new\\a\\b\\f.txt",
                "finish new\\a\\b",
                "finish new\\a",
            ]
        );
    }

    #[test]
    fn dropped_files_share_a_folder() {
        let common = |paths: &[&str]| {
            common_folder(&paths.iter().map(PathBuf::from).collect::<Vec<_>>())
                .map(|(folder, names)| (folder.shown(), names))
        };
        let names = |names: &[&str]| names.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            common(&["D:\\a\\x", "D:\\a\\y"]),
            Some(("D:\\a".into(), names(&["x", "y"])))
        );
        assert_eq!(
            common(&["D:\\a\\b\\x", "D:\\a\\y"]),
            Some(("D:\\a".into(), names(&["b\\x", "y"])))
        );
        assert_eq!(common(&["D:\\a\\x", "E:\\a\\y"]), None);
        assert_eq!(common(&["D:\\"]), None);
    }

    #[test]
    fn moves_by_rename_on_one_volume_and_by_copy_across() {
        let t = Temp::new("move");
        t.make(&["src\\a\\one.txt"]);
        let req = request(Move, t.at("src"), &["a"], Folder(t.at("dst")));
        let steps = plan_on(true, &req).steps(&StdEnumerator).unwrap();
        assert_eq!(t.show(&steps), ["rename src\\a > dst\\a"]);
        let steps = plan_on(false, &req).steps(&StdEnumerator).unwrap();
        assert_eq!(
            t.show(&steps),
            [
                "make dst\\a",
                "copy src\\a\\one.txt > dst\\a\\one.txt remove",
                "finish dst\\a",
                "rmdir src\\a",
            ]
        );
    }

    #[test]
    fn a_merging_move_keeps_the_source_folder_when_something_stays() {
        let t = Temp::new("merge");
        t.make(&["src\\a\\new.txt", "src\\a\\same.txt", "dst\\A\\same.txt"]);
        let req = request(Move, t.at("src"), &["a"], Folder(t.at("dst")));
        let mut plan = plan_on(true, &req);
        assert!(plan.steps(&StdEnumerator).is_err(), "undecided");
        let conflicts: Vec<_> = plan.conflicts().collect();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].source, t.at("src\\a\\same.txt"));
        assert_eq!(conflicts[0].target, t.at("dst\\a\\same.txt"));

        assert!(plan.decide(conflicts[0].id, Choice::Skip));
        let steps = plan.steps(&StdEnumerator).unwrap();
        assert_eq!(t.show(&steps), ["rename src\\a\\new.txt > dst\\a\\new.txt"]);
        assert_eq!(steps.totals.skipped, 1);

        assert!(plan.decide(conflicts[0].id, Choice::Overwrite));
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            [
                "rename src\\a\\new.txt > dst\\a\\new.txt",
                "rename src\\a\\same.txt > dst\\a\\same.txt replace",
                "rmdir src\\a",
            ]
        );
    }

    #[test]
    fn files_never_replace_folders_nor_folders_files() {
        let t = Temp::new("kinds");
        t.make(&["src\\x", "src\\y\\in.txt", "dst\\x\\", "dst\\y"]);
        let mut plan = plan_on(
            true,
            &request(Copy, t.at("src"), &["x", "y"], Folder(t.at("dst"))),
        );
        assert!(plan.conflicts().all(|c| !c.can_overwrite()));
        assert_eq!(plan.decide_all(Choice::Overwrite), 2, "both stay open");
        assert_eq!(plan.decide_all(Choice::KeepBoth), 0);
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            [
                "copy src\\x > dst\\x (2)",
                "make dst\\y (2)",
                "copy src\\y\\in.txt > dst\\y (2)\\in.txt",
                "finish dst\\y (2)",
            ]
        );
    }

    #[test]
    fn keep_both_finds_a_name_nobody_uses() {
        let t = Temp::new("both");
        t.make(&[
            "src\\r.tar.gz",
            "src\\r.tar (3).gz",
            "dst\\r.tar.gz",
            "dst\\R.tar (2).gz",
        ]);
        let names = ["r.tar.gz", "r.tar (3).gz"];
        let mut plan = plan_on(
            true,
            &request(Copy, t.at("src"), &names, Folder(t.at("dst"))),
        );
        assert_eq!(plan.decide_all(Choice::KeepBoth), 0);
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            [
                "copy src\\r.tar.gz > dst\\r.tar (4).gz",
                "copy src\\r.tar (3).gz > dst\\r.tar (3).gz",
            ]
        );
    }

    #[test]
    fn overwrite_older_compares_times() {
        let t = Temp::new("older");
        t.make(&[
            "src\\new.txt",
            "src\\old.txt",
            "dst\\new.txt",
            "dst\\old.txt",
        ]);
        let past = SystemTime::now() - Duration::from_secs(3600);
        for path in ["dst\\new.txt", "src\\old.txt"] {
            let file = fs::File::options().write(true).open(t.at(path)).unwrap();
            file.set_modified(past).unwrap();
        }
        let names = ["new.txt", "old.txt"];
        let mut plan = plan_on(
            true,
            &request(Copy, t.at("src"), &names, Folder(t.at("dst"))),
        );
        assert_eq!(plan.decide_all(Choice::OverwriteOlder), 0);
        assert_eq!(
            t.show(&plan.steps(&StdEnumerator).unwrap()),
            ["copy src\\new.txt > dst\\new.txt replace"]
        );
    }

    #[test]
    fn refuses_copies_onto_and_into_themselves_and_missing_sources() {
        let t = Temp::new("self");
        t.make(&["src\\a\\inner\\", "src\\f.txt", "src\\a\\a\\deep.txt"]);
        let refused = |req: Request| reasons(&plan_on(true, &req));
        let src = t.at("src");
        for op in [Copy, Move] {
            assert_eq!(
                refused(request(
                    op,
                    src.clone(),
                    &["f.txt", "a"],
                    Folder(t.at("SRC"))
                )),
                [Reason::OntoItself, Reason::OntoItself]
            );
            for inside in ["src\\a", "src\\A\\inner", "src\\a\\not\\yet"] {
                assert_eq!(
                    refused(request(op, src.clone(), &["a"], Folder(t.at(inside)))),
                    [Reason::IntoItself],
                    "{inside}"
                );
            }
            // src\a\a onto src\a, which holds it.
            assert_eq!(
                refused(request(op, t.at("src\\a"), &["a"], Folder(src.clone()))),
                [Reason::OverItsParent]
            );
        }
        assert_eq!(
            refused(request(
                Copy,
                src.clone(),
                &["gone", "..", "a\\..\\a", ""],
                Folder(t.at("dst"))
            )),
            [
                Reason::Gone,
                Reason::BadName,
                Reason::BadName,
                Reason::BadName
            ]
        );
        // A name that merely starts the same is a different folder.
        t.make(&["src\\ab\\"]);
        assert!(refused(request(Copy, src, &["a"], Folder(t.at("src\\ab")))).is_empty());
    }

    #[test]
    fn renames_in_place_even_when_only_the_case_changes() {
        let t = Temp::new("recase");
        t.make(&["src\\a\\", "src\\f.txt"]);
        let src = t.at("src");
        let to = |typed: &str, name: &str| destination(&src, &[name.into()], typed).unwrap();
        assert_eq!(to("A", "a"), As(src.join("A")));
        let steps = |op, name: &str, typed: &str| {
            let plan = plan_on(true, &request(op, src.clone(), &[name], to(typed, name)));
            (reasons(&plan), t.show(&plan.steps(&StdEnumerator).unwrap()))
        };
        assert_eq!(
            steps(Move, "a", "A"),
            (vec![], vec!["rename src\\a > src\\A".to_owned()])
        );
        assert_eq!(
            steps(Move, "f.txt", "g.txt").1,
            ["rename src\\f.txt > src\\g.txt"]
        );
        assert_eq!(steps(Copy, "f.txt", "F.TXT").0, [Reason::OntoItself]);
        assert_eq!(steps(Move, "f.txt", "f.txt").0, [Reason::OntoItself]);
    }

    #[test]
    fn reads_typed_destinations() {
        let t = Temp::new("typed");
        t.make(&["src\\f.txt", "dst\\file"]);
        let src = t.at("src");
        let one = [OsString::from("f.txt")];
        let two = [OsString::from("f.txt"), OsString::from("g.txt")];
        let at = |p: &str| t.at(p);
        assert_eq!(destination(&src, &one, "..\\dst"), Ok(Folder(at("dst"))));
        assert_eq!(
            destination(&src, &one, "..\\dst\\n.txt"),
            Ok(As(at("dst\\n.txt")))
        );
        assert_eq!(
            destination(&src, &one, "..\\dst\\n\\"),
            Ok(Folder(at("dst\\n")))
        );
        assert_eq!(
            destination(&src, &two, "..\\dst\\n"),
            Ok(Folder(at("dst\\n")))
        );
        assert_eq!(
            destination(&src, &one, "..\\dst\\file"),
            Ok(As(at("dst\\file")))
        );
        for (names, bad) in [
            (&two[..], "..\\dst\\file"),
            (&one[..], "..\\dst\\file\\x"),
            (&one[..], "..\\dst\\a*b"),
            (&one[..], "..\\dst\\nul\\x"),
            (&one[..], " "),
        ] {
            assert!(destination(&src, names, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_cancelled_plan_returns_nothing() {
        let t = Temp::new("cancel");
        t.make(&["src\\a\\one.txt"]);
        let result = Planner {
            enumerator: &StdEnumerator,
            same_volume: &|_, _| true,
            cancel: &AtomicBool::new(true),
        }
        .plan(&request(Copy, t.at("src"), &["a"], Folder(t.at("dst"))));
        assert_eq!(result.unwrap_err(), PlanError::Cancelled);
    }

    /// Lists like the real one, but fails for folders named `locked`.
    struct Locked;

    impl Enumerator for Locked {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            if dir.ends_with("locked") {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            StdEnumerator.enumerate(dir, sink)
        }

        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            StdEnumerator.stat(dir, name)
        }
    }

    #[test]
    fn an_unreadable_folder_is_reported_and_its_parent_stays() {
        let t = Temp::new("locked");
        t.make(&["src\\a\\locked\\x.txt", "src\\a\\ok.txt"]);
        let plan = Planner {
            enumerator: &Locked,
            same_volume: &|_, _| false,
            cancel: &AtomicBool::new(false),
        }
        .plan(&request(Move, t.at("src"), &["a"], Folder(t.at("dst"))))
        .unwrap();
        assert_eq!(plan.refused().len(), 1);
        assert_eq!(plan.refused()[0].path, t.at("src\\a\\locked"));
        assert_eq!(
            t.show(&plan.steps(&Locked).unwrap()),
            [
                "make dst\\a",
                "copy src\\a\\ok.txt > dst\\a\\ok.txt remove",
                "finish dst\\a",
            ]
        );
    }

    #[cfg(windows)]
    fn junction(link: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink: {made:?}");
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_kept_or_skipped_but_never_followed() {
        let t = Temp::new("links");
        t.make(&["src\\a\\f.txt", "outside\\precious.txt"]);
        junction(&t.at("src\\a\\out"), &t.at("outside"));
        junction(&t.at("src\\a\\loop"), &t.at("src"));
        let mut req = request(Move, t.at("src"), &["a"], Folder(t.at("dst")));
        let shown = t.show(&plan_on(false, &req).steps(&StdEnumerator).unwrap());
        assert!(
            shown.contains(&"link src\\a\\out > dst\\a\\out".to_owned()),
            "{shown:?}"
        );
        assert!(shown.contains(&"link src\\a\\loop > dst\\a\\loop".to_owned()));
        assert!(!shown.iter().any(|s| s.contains("precious")), "{shown:?}");
        assert_eq!(shown.last().unwrap(), "rmdir src\\a");

        req.links = Links::Skip;
        let shown = t.show(&plan_on(false, &req).steps(&StdEnumerator).unwrap());
        assert!(
            !shown
                .iter()
                .any(|s| s.starts_with("link") || s.starts_with("rmdir"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn sees_through_junctions_to_the_same_place() {
        let t = Temp::new("alias");
        t.make(&["src\\a\\f.txt", "src\\g.txt"]);
        junction(&t.at("alias"), &t.at("src"));
        let refused = |to: &str, name: &str| {
            reasons(&plan_on(
                true,
                &request(Copy, t.at("src"), &[name], Folder(t.at(to))),
            ))
        };
        assert_eq!(refused("alias", "g.txt"), [Reason::OntoItself]);
        assert_eq!(refused("alias\\a", "a"), [Reason::IntoItself]);

        // A junction at the target is not merged into.
        junction(&t.at("dst\\a"), &t.at("src\\a"));
        let plan = plan_on(
            true,
            &request(Copy, t.at("src"), &["a"], Folder(t.at("dst"))),
        );
        let conflicts: Vec<_> = plan.conflicts().collect();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].existing.0, NodeKind::Link);
        assert!(!conflicts[0].can_overwrite());
    }

    /// A server's folders, by path: names with their mode, and for links that
    /// of what they lead to.
    struct Listed(Vec<(PathBuf, &'static str, u32, u32)>);

    impl Enumerator for Listed {
        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            let mut found = None;
            self.enumerate(dir, &mut |entry| {
                if entry.name() == name {
                    found = Some(entry);
                }
                ControlFlow::Continue(())
            })?;
            Ok(found)
        }

        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            if !device::abilities(dir).far {
                return StdEnumerator.enumerate(dir, sink);
            }
            for (_, name, mode, there) in self.0.iter().filter(|item| item.0 == dir) {
                use crate::panel::entry::{Attributes, EntryKind, Rights};
                let kind = match there & 0o040_000 {
                    0 => EntryKind::File,
                    _ => EntryKind::Directory,
                };
                let attributes = Attributes {
                    reparse_point: mode != there,
                    ..Attributes::default()
                };
                let name = servers::shown_name(name.as_bytes());
                let entry = Entry::new(name.into(), kind, 1, None, attributes);
                let _ = sink(entry.with_rights(Rights {
                    mode: *mode,
                    there: *there,
                    user: String::new(),
                    group: String::new(),
                }));
            }
            Ok(())
        }
    }

    const FILE: u32 = 0o100_644;
    const FOLDER: u32 = 0o040_755;
    const LINK: u32 = 0o120_777;

    fn from_server(items: &[(&str, &'static str, u32, u32)]) -> (Listed, PathBuf) {
        let root = device::root_at(device::Kind::Ssh, "plan");
        let items = items
            .iter()
            .map(|&(dir, name, mode, there)| (root.join(dir), name, mode, there));
        (Listed(items.collect()), root.join("srv"))
    }

    fn plan_with(ops: &dyn Enumerator, request: &Request) -> Result<Plan, PlanError> {
        let planner = Planner {
            enumerator: ops,
            same_volume: &|_, _| false,
            cancel: &AtomicBool::new(false),
        };
        planner.plan(request)
    }

    #[test]
    fn names_from_servers_never_meet_here() {
        let t = Temp::new("server-names");
        let (ops, folder) = from_server(&[
            ("srv", "a", FOLDER, FOLDER),
            (r"srv\a", "x:y.txt", FILE, FILE),
            (r"srv\a", "x_y.txt", FILE, FILE),
            (r"srv\a", "File.txt", FILE, FILE),
            (r"srv\a", "file.txt", FILE, FILE),
            ("srv", "b:c", FILE, FILE),
            ("srv", "b_c", FILE, FILE),
        ]);
        let shown = servers::shown_name(b"b:c");
        let to = Destination::Folder(t.at("dst"));
        let mut request = request(Operation::Copy, folder, &["a", &shown, "b_c"], to);
        let plan = plan_with(&ops, &request).unwrap();
        assert_eq!(plan.refused().len(), 3);
        assert!(plan.has_odd_names());
        request.new_names = true;
        let plan = plan_with(&ops, &request).unwrap();
        assert!(plan.refused().is_empty() && !plan.has_odd_names());
        let steps = plan.steps(&ops).unwrap();
        let mut made: Vec<String> = steps
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::CopyFile { target, .. } => {
                    let below = target.strip_prefix(t.at("dst")).unwrap();
                    Some(below.shown())
                }
                _ => None,
            })
            .collect();
        made.sort();
        let wanted = [
            r"a\File.txt",
            r"a\file (2).txt",
            r"a\x_y (2).txt",
            r"a\x_y.txt",
            "b_c",
            "b_c (2)",
        ];
        assert_eq!(made, wanted);
    }

    #[test]
    fn servers_copy_to_servers() {
        let items = [
            ("srv", "x:y", FILE, FILE),
            ("srv", "X:y", FILE, FILE),
            ("srv", "to folder", LINK, FOLDER),
        ];
        let (ops, folder) = from_server(&items);
        let names = items.map(|item| servers::shown_name(item.1.as_bytes()));
        let names = [&*names[0], &*names[1], &*names[2]];
        let phone = Path::new(r"\\device:\plan\Storage\a");
        for to in [
            device::root_at(device::Kind::Ssh, "plan"),
            device::root_at(device::Kind::Ssh, "other"),
        ] {
            for operation in [Operation::Copy, Operation::Move] {
                let to = Destination::Folder(to.clone());
                let request = request(operation, folder.clone(), &names, to);
                let plan = plan_with(&ops, &request).unwrap();
                let reasons: Vec<_> = plan.refused().iter().map(|r| r.reason.clone()).collect();
                assert_eq!(reasons, [Reason::LinkToFolder]);
                let steps = plan.steps(&ops).unwrap().steps;
                let copies = steps.iter().filter(|s| matches!(s, Step::CopyFile { .. }));
                assert_eq!(copies.count(), 2);
            }
        }
        let to = Destination::Folder(phone.to_path_buf());
        let error = plan_with(&ops, &request(Operation::Copy, folder, &names, to));
        let Err(PlanError::Destination(why)) = error else {
            panic!("no refusal");
        };
        assert!(why.contains("from a phone"), "{why}");
    }

    #[test]
    fn links_on_servers_are_followed_to_files_only() {
        let t = Temp::new("server-links");
        let items = [
            ("srv", "to file", LINK, FILE),
            ("srv", "to folder", LINK, FOLDER),
            ("srv", "broken", LINK, 0),
            ("srv", "pipe", 0o010_644, 0o010_644),
        ];
        let (ops, folder) = from_server(&items);
        let to = Destination::Folder(t.at("dst"));
        let names = items.map(|item| item.1);
        let mut request = request(Operation::Move, folder, &names, to);
        let plan = plan_with(&ops, &request).unwrap();
        let reasons: Vec<_> = plan.refused().iter().map(|r| r.reason.clone()).collect();
        assert_eq!(
            reasons,
            [Reason::LinkToFolder, Reason::BrokenLink, Reason::Special]
        );
        let steps = plan.steps(&ops).unwrap().steps;
        assert!(
            matches!(&steps[..], [Step::CopyFile { source, .. }] if source.ends_with("to file"))
        );
        request.links = Links::Skip;
        let plan = plan_with(&ops, &request).unwrap();
        assert!(plan.is_empty() && plan.refused().len() == 1);
    }
}
