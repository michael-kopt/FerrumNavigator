//! Comparing what two panels show: which files are on one side only, newer
//! on one side, or different.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use crate::archive::zip::crc32;
use crate::panel::entry::Entry;
use crate::panel::loader::Enumerator;
use crate::remote::device::{self, Shown};
use crate::remote::through::Through;
use crate::text::group_digits;

/// Files are read in pieces of this size, by turns.
const PIECE: usize = 1 << 20;
/// Problems named in the summary; the others are only counted.
const NAMED: usize = 5;

/// An entry as it is compared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Item {
    /// Below the panel's location.
    pub path: PathBuf,
    pub is_folder: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// A link, or a file kept in the cloud.
    pub reparse_point: bool,
}

impl From<&Entry> for Item {
    fn from(entry: &Entry) -> Self {
        Self {
            path: entry.path(),
            is_folder: entry.is_dir(),
            size: entry.size(),
            modified: entry.modified(),
            reparse_point: entry.attributes().reparse_point,
        }
    }
}

impl Item {
    fn judge(&self, other: &Item, tolerance: Duration) -> Verdict {
        judge(
            (self.size, self.modified),
            (other.size, other.modified),
            tolerance,
        )
    }
}

/// What one panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub root: PathBuf,
    pub items: Vec<Item>,
    pub in_archive: bool,
    /// Some subfolders of a branch view could not be read.
    pub gaps: bool,
}

impl Listed {
    /// Whether both list the same, in whatever order.
    pub fn same_as(mut self, mut other: Listed) -> bool {
        if self != other {
            self.items.sort_unstable();
            other.items.sort_unstable();
        }
        self == other
    }

    fn is_link(&self, item: &Item) -> bool {
        // Cloud files are reparse points too, but not links.
        item.reparse_point
            && (self.in_archive
                || std::fs::symlink_metadata(self.root.join(&item.path))
                    .map_or(true, |m| m.file_type().is_symlink()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Dates no further apart than this are the same: FAT keeps them to two
    /// seconds, and some network drives are not exact either.
    pub tolerance: Duration,
    /// Reads files of the same size. Then their dates do not matter, except
    /// to tell which of two different files is newer.
    pub contents: bool,
}

/// What was found out. Pairs are left, right.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    /// What to mark on each side: files that are only there, newer there or
    /// different, and folders that are only there.
    pub marks: [HashSet<PathBuf>; 2],
    /// The files that are the same on both sides.
    pub same_paths: [HashSet<PathBuf>; 2],
    pub files_only: [usize; 2],
    pub folders_only: [usize; 2],
    pub newer: [usize; 2],
    /// Different, and neither is newer.
    pub different: usize,
    pub same: usize,
    /// Folders on both sides, which are not looked into.
    pub folders: usize,
    /// Pairs about which nothing can be said: links, and files that could
    /// not be read.
    pub unknown: usize,
    pub problems: Vec<String>,
    pub gaps: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Same,
    /// The index of the newer side.
    Newer(usize),
    Different,
}

/// By size and date alone, which are given for each file.
pub(crate) fn judge(
    left: (u64, Option<SystemTime>),
    right: (u64, Option<SystemTime>),
    tolerance: Duration,
) -> Verdict {
    if let (Some(l), Some(r)) = (left.1, right.1) {
        if l.duration_since(r).is_ok_and(|d| d > tolerance) {
            return Verdict::Newer(0);
        }
        if r.duration_since(l).is_ok_and(|d| d > tolerance) {
            return Verdict::Newer(1);
        }
    }
    if left.0 == right.0 {
        Verdict::Same
    } else {
        Verdict::Different
    }
}

/// The right item for each left one. Names that differ only in case belong
/// together, unless there is one that is exactly the same.
fn pairs(left: &[Item], right: &[Item], exactly: bool) -> Vec<Option<usize>> {
    let mut found = vec![None; left.len()];
    let mut exact: HashMap<&Path, usize> = right
        .iter()
        .enumerate()
        .map(|(i, item)| (item.path.as_path(), i))
        .collect();
    for (item, found) in left.iter().zip(&mut found) {
        *found = exact.remove(item.path.as_path());
    }
    // Only real text: in lossy text different names could look the same.
    let folded = |path: &Path| path.to_str().map(str::to_lowercase);
    let mut rest: HashMap<String, usize> = exact
        .into_iter()
        .filter_map(|(path, i)| Some((folded(path)?, i)))
        .collect();
    if exactly || rest.is_empty() {
        return found;
    }
    for (item, found) in left.iter().zip(&mut found) {
        if found.is_none() {
            *found = folded(&item.path).and_then(|key| rest.remove(&key));
        }
    }
    found
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Stopped.")
}

/// `told` gets how far it is, and says whether to go on.
fn open<'a>(path: &Path, told: &'a mut dyn FnMut(u64) -> bool) -> io::Result<Box<dyn Read + 'a>> {
    if !device::is_on(path) {
        return Ok(Box::new(File::open(path)?));
    }
    let size = device::stamp(path)?.size;
    Ok(Box::new(Through::new(path, size, told)))
}

fn fill(file: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut have = 0;
    while have < buf.len() {
        match file.read(&mut buf[have..]) {
            Ok(0) => break,
            Ok(n) => have += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(have)
}

/// Compares contents; keeps its buffers for the next files.
#[derive(Debug, Default)]
pub(crate) struct Contents([Vec<u8>; 2]);

impl Contents {
    /// Reads two files, which have the same size, until they differ. `each`
    /// gets the size of every piece. For a file in an archive the checksum
    /// that the archive has must do, or it would be unpacked.
    pub fn same(
        &mut self,
        paths: [&Path; 2],
        source: &dyn Enumerator,
        cancel: &AtomicBool,
        each: &mut dyn FnMut(u64),
    ) -> io::Result<bool> {
        let explain = |path: &Path, error: io::Error| {
            io::Error::new(error.kind(), format!("{}: {error}", path.shown()))
        };
        let go_on = || !cancel.load(Ordering::Relaxed);
        let known = |path: &Path| source.checksum(path, &go_on).map_err(|e| explain(path, e));
        let sums = [known(paths[0])?, known(paths[1])?];
        if sums != [None, None] {
            let mut read = |path: &Path| -> io::Result<u32> {
                let mut told = |_| go_on();
                let mut file = open(path, &mut told).map_err(|e| explain(path, e))?;
                let piece = &mut self.0[0];
                piece.resize(PIECE, 0);
                let mut crc = 0;
                loop {
                    if !go_on() {
                        return Err(stopped());
                    }
                    let count = fill(&mut *file, piece).map_err(|e| explain(path, e))?;
                    if count == 0 {
                        return Ok(crc);
                    }
                    crc = crc32(crc, &piece[..count]);
                    each(count as u64);
                }
            };
            let mut sum = |side: usize| sums[side].map_or_else(|| read(paths[side]), Ok);
            return Ok(sum(0)? == sum(1)?);
        }
        if device::same_place(paths[0], paths[1]) {
            // Without having the contents sent here, where the server can.
            match device::is_same(paths[0], paths[1], &mut |_| go_on()) {
                Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
                done => return done.map_err(|e| explain(paths[0], e)),
            }
        }
        let (mut told, mut told_too) = (|_| go_on(), |_| go_on());
        let mut left_file = open(paths[0], &mut told).map_err(|e| explain(paths[0], e))?;
        let mut right_file = open(paths[1], &mut told_too).map_err(|e| explain(paths[1], e))?;
        let [a, b] = &mut self.0;
        a.resize(PIECE, 0);
        b.resize(PIECE, 0);
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(stopped());
            }
            let left = fill(&mut *left_file, a).map_err(|e| explain(paths[0], e))?;
            let right = fill(&mut *right_file, b).map_err(|e| explain(paths[1], e))?;
            if a[..left] != b[..right] {
                return Ok(false);
            }
            if left == 0 {
                return Ok(true);
            }
            each(left as u64);
        }
    }
}

/// Compares two listings, whose files `source` knows. `progress` gets the percentage of the contents
/// read. Fails only when it is stopped.
pub fn compare(
    sides: &[Listed; 2],
    options: Options,
    source: &dyn Enumerator,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u8),
) -> io::Result<Comparison> {
    let [left, right] = sides;
    let mut result = Comparison {
        gaps: left.gaps || right.gaps,
        ..Comparison::default()
    };
    // Between servers "a" and "A" are two names.
    let exactly =
        device::abilities(&left.root).like_unix && device::abilities(&right.root).like_unix;
    let found = pairs(&left.items, &right.items, exactly);
    let mut only = [Vec::new(), Vec::new()];
    let mut paired = vec![false; right.items.len()];
    let mut to_read = Vec::new();
    for (item, found) in left.items.iter().zip(&found) {
        let Some(index) = *found else {
            only[0].push(item);
            continue;
        };
        paired[index] = true;
        let other = &right.items[index];
        if cancel.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        if item.is_folder && other.is_folder {
            result.folders += 1;
        } else if item.is_folder != other.is_folder {
            result.count(item, other, Verdict::Different);
        } else if left.is_link(item) || right.is_link(other) {
            result.unknown += 1;
            result.problem(format!("{}: this is a link", item.path.display()));
        } else if options.contents && item.size == other.size && item.size > 0 {
            to_read.push((item, other));
        } else if options.contents && item.size == other.size {
            result.count(item, other, Verdict::Same);
        } else {
            result.count(item, other, item.judge(other, options.tolerance));
        }
    }
    let rest = right.items.iter().zip(&paired);
    only[1].extend(rest.filter(|(_, paired)| !**paired).map(|(item, _)| item));
    for (side, items) in only.into_iter().enumerate() {
        for item in items {
            result.marks[side].insert(item.path.clone());
            if item.is_folder {
                result.folders_only[side] += 1;
            } else {
                result.files_only[side] += 1;
            }
        }
    }

    let total: u64 = to_read.iter().map(|(item, _)| item.size).sum();
    let mut before = 0u64;
    let mut contents = Contents::default();
    for (item, other) in to_read {
        let mut done = before;
        let paths = [left.root.join(&item.path), right.root.join(&other.path)];
        let same = contents.same([&paths[0], &paths[1]], source, cancel, &mut |size| {
            done += size;
            progress((done.min(total) as f64 / total as f64 * 100.0) as u8);
        });
        if cancel.load(Ordering::Relaxed) {
            return Err(stopped());
        }
        match same {
            Ok(true) => result.count(item, other, Verdict::Same),
            Ok(false) => {
                let verdict = match item.judge(other, options.tolerance) {
                    Verdict::Same => Verdict::Different,
                    verdict => verdict,
                };
                result.count(item, other, verdict);
            }
            Err(error) => {
                result.unknown += 1;
                result.problem(error.to_string());
            }
        }
        before = before.saturating_add(item.size);
    }
    Ok(result)
}

fn plural(count: usize, one: &str, many: &str, separator: &str) -> String {
    let word = if count == 1 { one } else { many };
    format!("{} {word}", group_digits(count as u64, separator))
}

impl Comparison {
    fn count(&mut self, left: &Item, right: &Item, verdict: Verdict) {
        let marked: &[usize] = match verdict {
            Verdict::Same => {
                self.same += 1;
                for (paths, item) in self.same_paths.iter_mut().zip([left, right]) {
                    paths.insert(item.path.clone());
                }
                &[]
            }
            Verdict::Newer(side) => {
                self.newer[side] += 1;
                if side == 0 { &[0] } else { &[1] }
            }
            Verdict::Different => {
                self.different += 1;
                &[0, 1]
            }
        };
        for &side in marked {
            self.marks[side].insert([left, right][side].path.clone());
        }
    }

    fn problem(&mut self, text: String) {
        if self.problems.len() < NAMED {
            self.problems.push(text);
        }
    }

    /// Whether both sides have the same files and folders, as far as is
    /// known.
    pub fn no_differences(&self) -> bool {
        self.marks.iter().all(HashSet::is_empty)
    }

    /// The summary. `hidden` counts what the quick filters kept from being
    /// marked.
    pub fn text(&self, options: Options, hidden: usize, separator: &str) -> String {
        let files = |count| plural(count, "file", "files", separator);
        let folders = |count| plural(count, "folder", "folders", separator);
        let mut lines = Vec::new();
        if self.no_differences() {
            lines.push("No differences were found.".to_owned());
        } else {
            lines.push("What differs is marked.".to_owned());
            lines.push(String::new());
            for (side, name) in ["Left", "Right"].into_iter().enumerate() {
                let mut parts = Vec::new();
                if self.files_only[side] > 0 {
                    parts.push(format!("{} only here", files(self.files_only[side])));
                }
                if self.folders_only[side] > 0 {
                    parts.push(format!("{} only here", folders(self.folders_only[side])));
                }
                if self.newer[side] > 0 {
                    parts.push(format!("{} newer", files(self.newer[side])));
                }
                if parts.is_empty() {
                    parts.push("nothing only here or newer".to_owned());
                }
                lines.push(format!("{name}: {}", parts.join(", ")));
            }
            if self.different > 0 {
                lines.push(format!(
                    "Both: {} different, neither one newer",
                    files(self.different)
                ));
            }
        }
        lines.push(String::new());
        let how = if options.contents {
            "contents"
        } else {
            "size and date"
        };
        lines.push(format!("{} the same by {how}.", files(self.same)));
        if self.folders > 0 {
            lines.push(format!(
                "{} on both sides, not looked into.",
                folders(self.folders)
            ));
        }
        if hidden > 0 {
            lines.push(format!(
                "{} not marked, because the quick filter hides them.",
                plural(hidden, "item", "items", separator)
            ));
        }
        if self.gaps {
            lines.push(
                "Some subfolders could not be read. What is \u{201c}only here\u{201d} may be in them."
                    .to_owned(),
            );
        }
        if self.unknown > 0 {
            lines.push(String::new());
            lines.push(format!("{} not compared:", files(self.unknown)));
            lines.extend(self.problems.iter().cloned());
            if self.unknown > self.problems.len() {
                lines.push("\u{2026}".to_owned());
            }
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::loader::StdEnumerator;
    use std::sync::Arc;
    use std::time::UNIX_EPOCH;

    fn item(path: &str, size: u64, second: u64) -> Item {
        Item {
            path: path.into(),
            is_folder: false,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(second)),
            reparse_point: false,
        }
    }

    fn folder(path: &str) -> Item {
        Item {
            is_folder: true,
            modified: None,
            ..item(path, 0, 0)
        }
    }

    fn listed(root: &Path, items: Vec<Item>) -> Listed {
        Listed {
            root: root.to_path_buf(),
            items,
            in_archive: false,
            gaps: false,
        }
    }

    const QUICK: Options = Options {
        tolerance: Duration::from_secs(2),
        contents: false,
    };
    const CONTENTS: Options = Options {
        contents: true,
        ..QUICK
    };

    fn quick(left: Vec<Item>, right: Vec<Item>) -> Comparison {
        let sides = [left, right].map(|items| listed(Path::new("/none"), items));
        compare(
            &sides,
            QUICK,
            &StdEnumerator,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap()
    }

    fn marks(found: &Comparison) -> [Vec<String>; 2] {
        [0, 1].map(|side| {
            let mut names: Vec<_> = found.marks[side]
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            names.sort();
            names
        })
    }

    #[test]
    fn marks_what_is_missing_newer_or_different() {
        let found = quick(
            vec![
                item("same", 5, 100),
                item("almost", 5, 100),
                item("newer", 5, 103),
                item("older", 9, 100),
                item("size", 5, 100),
                item("left", 5, 100),
                folder("both"),
                folder("here"),
                folder("kind"),
            ],
            vec![
                item("size", 6, 101),
                item("right", 5, 100),
                folder("both"),
                item("older", 5, 200),
                item("newer", 5, 100),
                item("almost", 5, 102),
                item("same", 5, 100),
                item("kind", 0, 100),
            ],
        );
        assert_eq!(
            marks(&found),
            [
                vec!["here", "kind", "left", "newer", "size"],
                vec!["kind", "older", "right", "size"]
            ]
        );
        assert_eq!((found.files_only, found.folders_only), ([1, 1], [1, 0]));
        assert_eq!((found.newer, found.different), ([1, 1], 2));
        assert_eq!((found.same, found.folders, found.unknown), (2, 1, 0));
        let text = found.text(QUICK, 3, ",");
        for part in [
            "Left: 1 file only here, 1 folder only here, 1 file newer",
            "Right: 1 file only here, 1 file newer",
            "Both: 2 files different",
            "2 files the same by size and date",
            "3 items not marked",
        ] {
            assert!(text.contains(part), "{text}");
        }
    }

    #[test]
    fn names_that_differ_in_case_belong_together_but_exact_ones_first() {
        let found = quick(
            vec![item("ReadMe", 1, 0), item("a/X.txt", 1, 0)],
            vec![item("README", 1, 0), item("A/x.TXT", 1, 0)],
        );
        assert!(found.no_differences() && found.same == 2);
        assert!(found.text(QUICK, 0, ",").starts_with("No differences"));
        // A folder that tells case apart, against one that does not.
        let found = quick(
            vec![item("readme", 1, 0), item("Readme", 2, 0)],
            vec![item("Readme", 2, 0)],
        );
        assert_eq!(marks(&found), [vec!["readme"], vec![]]);
        assert_eq!(found.same, 1);
    }

    #[test]
    fn a_missing_date_leaves_the_size() {
        let undated = |size| Item {
            modified: None,
            ..item("a", size, 0)
        };
        assert_eq!(quick(vec![undated(1)], vec![item("a", 1, 50)]).same, 1);
        assert_eq!(quick(vec![undated(1)], vec![item("a", 2, 50)]).different, 1);
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path = crate::testing::temp_root()
                .join(format!("ferrum-compare-{name}-{}", std::process::id()));
            std::fs::create_dir_all(path.join("l")).unwrap();
            std::fs::create_dir_all(path.join("r")).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, left: &[u8], right: &[u8]) {
            std::fs::write(self.0.join("l").join(name), left).unwrap();
            std::fs::write(self.0.join("r").join(name), right).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn contents_decide_where_the_sizes_are_the_same() {
        let temp = Temp::new("contents");
        let long = vec![7; PIECE + 10];
        let mut other = long.clone();
        other[PIECE + 9] = 8;
        temp.write("equal", &long, &long);
        temp.write("tail", &long, &other);
        temp.write("dated", b"abc", b"abd");
        std::fs::write(temp.0.join("l/gone"), b"abc").unwrap();
        let size = long.len() as u64;
        let left = vec![
            item("equal", size, 0),
            item("tail", size, 0),
            item("dated", 3, 0),
            item("gone", 3, 0),
            item("empty", 0, 0),
            item("longer", 4, 0),
        ];
        // The equal ones have dates that are far apart.
        let right = vec![
            item("equal", size, 900),
            item("tail", size, 0),
            item("dated", 3, 900),
            item("gone", 3, 0),
            item("empty", 0, 900),
            item("longer", 5, 900),
        ];
        let sides = [
            listed(&temp.0.join("l"), left),
            listed(&temp.0.join("r"), right),
        ];
        let mut percents = Vec::new();
        let go = AtomicBool::new(false);
        let found = compare(&sides, CONTENTS, &StdEnumerator, &go, &mut |p| {
            percents.push(p)
        })
        .unwrap();
        assert_eq!(
            marks(&found),
            [vec!["tail"], vec!["dated", "longer", "tail"]]
        );
        assert_eq!((found.same, found.different, found.newer), (2, 1, [0, 2]));
        assert_eq!(found.unknown, 1);
        assert!(found.problems[0].contains("gone"), "{:?}", found.problems);
        assert!(percents.is_sorted() && percents.last() <= Some(&100));

        let stop = AtomicBool::new(false);
        let stopped = compare(&sides, CONTENTS, &StdEnumerator, &stop, &mut |_| {
            stop.store(true, Ordering::Relaxed);
        });
        assert_eq!(stopped.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn listings_are_the_same_in_any_order() {
        let list = |items| listed(Path::new("/"), items);
        let (a, b) = (item("a", 1, 0), item("b", 1, 0));
        let both = list(vec![a.clone(), b.clone()]);
        assert!(both.clone().same_as(list(vec![b.clone(), a.clone()])));
        assert!(!both.clone().same_as(list(vec![a.clone()])));
        assert!(!both.same_as(list(vec![a, item("b", 1, 1)])));
    }

    #[test]
    #[ignore = "a measurement"]
    fn a_hundred_thousand_files_take_little_time() {
        let items = |second| {
            let name = |i| format!("Some file name {i}.txt");
            (0..100_000).map(|i| item(&name(i), i, second)).collect()
        };
        let started = std::time::Instant::now();
        let found = quick(items(0), items(9));
        println!("{:?}, {} newer", started.elapsed(), found.newer[1]);
    }

    #[test]
    fn a_compressed_archive_can_be_stopped_or_damaged() {
        let temp = Temp::new("packed");
        let bytes = crate::archive::packed::tests::SMALL[0].1;
        let archive = temp.0.join("a.tar.gz");
        std::fs::write(&archive, bytes).unwrap();
        temp.write("top.txt", b"top", b"tap");
        let archives = || crate::archive::Archives::new(Arc::new(StdEnumerator), |_| None);
        let inside = archive.join("top.txt");
        let compare = |source: &dyn Enumerator, side: &str, stop: bool| {
            let file = temp.0.join(side).join("top.txt");
            let stop = AtomicBool::new(stop);
            Contents::default().same([&inside, &file], source, &stop, &mut |_| {})
        };
        assert!(compare(&archives(), "l", false).unwrap());
        assert!(!compare(&archives(), "r", false).unwrap());
        assert!(compare(&archives(), "l", true).is_err());
        // Replaced by a broken one after its index was read.
        let source = archives();
        assert!(compare(&source, "l", false).unwrap());
        std::fs::write(&archive, &bytes[..bytes.len() / 2]).unwrap();
        assert!(compare(&source, "l", false).is_err());
    }
}
