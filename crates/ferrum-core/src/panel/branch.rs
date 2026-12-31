//! The branch view: every file below a folder in one flat list.
//!
//! Entries carry the folder they are in, relative to the root, so files
//! with the same name stay apart. Folders themselves are not listed.
//! Junctions and symbolic links are counted but not entered, so a cycle
//! cannot make the walk run forever and no file is listed twice.
//!
//! The results of a search ([`Found`]) are shown the same way, as a fixed
//! list of paths, which may include folders.

use std::collections::HashSet;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::panel::entry::{Entry, Folder};
use crate::panel::loader::Enumerator;
use crate::panel::mask::Mask;

/// What to list. Text form: `levels | patterns`, both optional. `2|.git\;*.tmp`
/// goes two levels down, skips folders named `.git` and leaves out `*.tmp`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchOptions {
    text: String,
    /// Levels of subfolders to enter; `None` is all of them.
    depth: Option<usize>,
    exclude: Mask,
}

impl BranchOptions {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (levels, exclude) = text.split_once('|').unwrap_or((text, ""));
        let levels = levels.trim();
        let depth = if levels.is_empty() {
            None
        } else {
            Some(levels.parse().map_err(|_| {
                format!(
                    "\"{levels}\" is not a number of levels.\n\n\
                     Type levels|patterns to leave out, for example 2|.git\\;*.tmp"
                )
            })?)
        };
        Ok(Self {
            text: text.to_owned(),
            depth,
            exclude: Mask::parse(exclude),
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// What a panel lists instead of one folder's contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    Tree(BranchOptions),
    Found(Arc<Found>),
}

impl Listing {
    /// For the path bar.
    pub fn title(&self) -> String {
        match self {
            Listing::Tree(options) => format!("branch view {}", options.text)
                .trim_end()
                .to_owned(),
            Listing::Found(found) => format!("found: {}", found.label),
        }
    }
}

/// The results of a search, to show in a panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    root: PathBuf,
    /// Below `root`, each once.
    names: Vec<PathBuf>,
    label: String,
    incomplete: bool,
}

impl Found {
    /// `paths` were found in the folders `searched`. `label` says what was
    /// looked for; `incomplete` that there may be more. `None` when no
    /// folder holds all those searched, as on different drives.
    pub fn new(
        searched: &[PathBuf],
        paths: impl IntoIterator<Item = PathBuf>,
        label: String,
        incomplete: bool,
    ) -> Option<Self> {
        let mut root = searched.first()?.as_path();
        while !searched.iter().all(|s| relative_to(root, s).is_some()) {
            root = root.parent()?;
        }
        let mut seen = HashSet::new();
        let names = paths
            .into_iter()
            .filter_map(|path| relative_to(root, &path))
            // Folders searched may lie inside each other.
            .filter(|name| seen.insert(name.to_string_lossy().to_lowercase()))
            .collect();
        Some(Self {
            root: root.to_path_buf(),
            names,
            label,
            incomplete,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn names(&self) -> &[PathBuf] {
        &self.names
    }

    pub fn incomplete(&self) -> bool {
        self.incomplete
    }

    pub(crate) fn rename(&mut self, new_path: &dyn Fn(&Path) -> Option<PathBuf>) {
        for name in &mut self.names {
            if let Some(new) = new_path(name) {
                *name = new;
            }
        }
    }
}

/// The rest of `path` below `root`, ignoring case; `None` when it is
/// elsewhere, empty when they are the same.
pub(crate) fn relative_to(root: &Path, path: &Path) -> Option<PathBuf> {
    let mut rest = path.components();
    for part in root.components() {
        let next = rest.next()?;
        if next.as_os_str().to_string_lossy().to_lowercase()
            != part.as_os_str().to_string_lossy().to_lowercase()
        {
            return None;
        }
    }
    // Joined anew, so that `/` becomes the separator that entries have.
    Some(rest.collect())
}

/// Where `path` is after `from` was renamed `to`: the same item, or one
/// inside it. `None` for others.
pub(crate) fn after_rename(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = relative_to(from, path)?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

/// What is in a folder, on all levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Contents {
    pub bytes: u64,
    /// The same with every file rounded up to whole clusters of the drive.
    pub on_disk: u64,
    pub files: u64,
    pub folders: u64,
    /// Folders that could not be read.
    pub unreadable: u64,
}

/// Counts what is in a folder. Links in it are not entered, and what cannot
/// be read counts as empty. `go_on` gets the numbers so far after each item;
/// when it returns `false` that stops it, with `None`.
pub fn contents(
    enumerator: &dyn Enumerator,
    folder: &Path,
    cluster: u64,
    go_on: &mut dyn FnMut(&Contents) -> bool,
) -> Option<Contents> {
    let cluster = cluster.max(1);
    let mut found = Contents::default();
    let mut open = vec![folder.to_path_buf()];
    let mut stopped = false;
    while let Some(folder) = open.pop() {
        let read = enumerator.enumerate(&folder, &mut |entry| {
            if entry.is_dir() {
                found.folders += 1;
                if !entry.attributes().reparse_point {
                    open.push(folder.join(entry.name()));
                }
            } else {
                let used = entry.size().div_ceil(cluster).saturating_mul(cluster);
                found.files += 1;
                found.bytes = found.bytes.saturating_add(entry.size());
                found.on_disk = found.on_disk.saturating_add(used);
            }
            stopped = !go_on(&found);
            if stopped {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        found.unreadable += u64::from(read.is_err());
        if stopped || !go_on(&found) {
            return None;
        }
    }
    Some(found)
}

/// Looks single paths up, sharing the folder between neighbours.
pub(crate) struct Lookup<'a> {
    pub enumerator: &'a dyn Enumerator,
    pub root: &'a Path,
    pub folder: Option<Arc<Folder>>,
}

impl Lookup<'_> {
    /// `None` when there is nothing at `path`, below the root, any more.
    pub fn get(&mut self, path: &Path) -> io::Result<Option<Entry>> {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        let entry = match self.enumerator.stat(&self.root.join(parent), name) {
            // Its folder went away as well.
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            other => other?,
        };
        if parent.as_os_str().is_empty() {
            return Ok(entry);
        }
        let known = Folder::new(parent.to_path_buf());
        if self.folder.as_deref() != Some(&known) {
            self.folder = Some(Arc::new(known));
        }
        Ok(entry.zip(self.folder.clone()).map(|(e, f)| e.in_folder(f)))
    }
}

/// Lists what is still there of a search's results.
pub fn list_found(
    enumerator: &dyn Enumerator,
    found: &Found,
    sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
) -> Scan {
    let mut scan = Scan::default();
    let mut lookup = Lookup {
        enumerator,
        root: &found.root,
        folder: None,
    };
    for name in &found.names {
        match lookup.get(name) {
            Ok(Some(entry)) => {
                if sink(entry).is_break() {
                    break;
                }
            }
            Ok(None) => {}
            Err(error) => {
                scan.unreadable += 1;
                scan.first_error
                    .get_or_insert_with(|| format!("{}: {error}", name.display()));
            }
        }
    }
    scan
}

/// How a walk went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    pub folders: usize,
    /// Folders that could not be listed, or not completely; for search
    /// results, items that could not be looked up.
    pub unreadable: usize,
    /// The first such folder and why.
    pub first_error: Option<String>,
    /// Links to folders, which are not entered.
    pub links: usize,
}

/// Lists the files below `root`. Fails only when `root` itself cannot be
/// listed. `sink` stops the walk by returning `Break`.
pub fn walk(
    enumerator: &dyn Enumerator,
    root: &Path,
    options: &BranchOptions,
    sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
) -> io::Result<Scan> {
    let mut scan = Scan::default();
    let mut pending = vec![(PathBuf::new(), 0usize)];
    while let Some((relative, depth)) = pending.pop() {
        let dir = root.join(&relative);
        let folder =
            (!relative.as_os_str().is_empty()).then(|| Arc::new(Folder::new(relative.clone())));
        let mut inside = Vec::new();
        let mut stopped = false;
        let listed = enumerator.enumerate(&dir, &mut |entry| {
            if options
                .exclude
                .matches_name(entry.sort_key(), entry.is_dir())
            {
                return ControlFlow::Continue(());
            }
            if entry.is_dir() {
                if options.depth.is_none_or(|limit| depth < limit) {
                    inside.push(entry);
                }
                return ControlFlow::Continue(());
            }
            let flow = sink(match &folder {
                Some(folder) => entry.in_folder(folder.clone()),
                None => entry,
            });
            stopped = flow.is_break();
            flow
        });
        if stopped {
            return Ok(scan);
        }
        match listed {
            Ok(()) => scan.folders += 1,
            Err(error) if depth == 0 => return Err(error),
            Err(error) => {
                scan.unreadable += 1;
                scan.first_error
                    .get_or_insert_with(|| format!("{}: {error}", relative.display()));
            }
        }
        // Reversed, so folders are entered in listing order.
        for entry in inside.into_iter().rev() {
            // Cloud folders are reparse points too, but not links.
            let link = entry.attributes().reparse_point
                && std::fs::symlink_metadata(dir.join(entry.name()))
                    .map_or(true, |m| m.file_type().is_symlink());
            if link {
                scan.links += 1;
            } else {
                pending.push((relative.join(entry.name()), depth + 1));
            }
        }
    }
    Ok(scan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::loader::StdEnumerator;
    use std::ffi::OsStr;
    use std::fs;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str, files: &[&str]) -> Self {
            let dir = crate::testing::temp_root()
                .join(format!("ferrum-branch-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for file in files {
                let path = dir.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, file).unwrap();
            }
            Self(dir)
        }

        fn list(&self, options: &str) -> Vec<String> {
            let options = BranchOptions::parse(options).unwrap();
            let mut found = Vec::new();
            walk(&StdEnumerator, &self.0, &options, &mut |entry| {
                found.push(entry.path().to_string_lossy().replace('\\', "/"));
                ControlFlow::Continue(())
            })
            .unwrap();
            found.sort();
            found
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lists_files_with_their_folders_within_limits() {
        let t = Temp::new(
            "walk",
            &["a.txt", "one/a.txt", "one/two/b.tmp", ".git/x", "c.tmp"],
        );
        assert_eq!(
            t.list(""),
            [".git/x", "a.txt", "c.tmp", "one/a.txt", "one/two/b.tmp"]
        );
        assert_eq!(t.list("0"), ["a.txt", "c.tmp"]);
        assert_eq!(t.list("1|.git\\"), ["a.txt", "c.tmp", "one/a.txt"]);
        assert_eq!(t.list(" | *.tmp ; .git\\"), ["a.txt", "one/a.txt"]);
        assert!(BranchOptions::parse("deep").is_err());
    }

    #[test]
    fn found_paths_get_one_root_and_are_listed_once() {
        let t = Temp::new("found", &["a/x.txt", "b/x.txt", "b/c/y.txt"]);
        let at = |path: &str| t.0.join(path);
        let paths = ["a/x.txt", "b/c", "b/c/y.txt", "b/C/Y.txt", "b/gone"].map(at);
        let mut found =
            Found::new(&[at("a"), at("B"), at("b/c")], paths, "x".into(), false).unwrap();
        assert_eq!(found.root(), t.0);
        assert_eq!(found.names().len(), 4);
        let list = |found: &Found| {
            let mut listed = Vec::new();
            list_found(&StdEnumerator, found, &mut |entry| {
                listed.push(entry.path().to_string_lossy().replace('\\', "/"));
                ControlFlow::Continue(())
            });
            listed
        };
        assert_eq!(list(&found), ["a/x.txt", "b/c", "b/c/y.txt"]);
        fs::rename(at("b"), at("new")).unwrap();
        found.rename(&|p| after_rename(p, Path::new("B"), Path::new("new")));
        assert_eq!(list(&found), ["a/x.txt", "new/c", "new/c/y.txt"]);
        // One folder searched is the root itself.
        let one = Found::new(&[at("a")], [at("a/x.txt")], String::new(), false).unwrap();
        assert_eq!(one.names(), [Path::new("x.txt")]);
        let drives = ["D:\\".into(), "E:\\".into()];
        assert!(!cfg!(windows) || Found::new(&drives, [], String::new(), false).is_none());
    }

    #[test]
    fn paths_are_compared_without_case() {
        let rest = |root: &str, path: &str| relative_to(Path::new(root), Path::new(path));
        assert_eq!(rest("/A/b", "/a/B/c/d"), Some("c/d".into()));
        assert_eq!(rest("/a", "/A"), Some("".into()));
        assert_eq!(rest("/a", "/ab"), None);
        assert_eq!(rest("/a/b", "/a"), None);
    }

    /// Fails for one folder, as when access is denied.
    struct Denies;

    impl Enumerator for Denies {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            if dir.ends_with("closed") {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            StdEnumerator.enumerate(dir, sink)
        }
        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            StdEnumerator.stat(dir, name)
        }
    }

    #[test]
    fn unreadable_folders_are_counted_and_stopping_stops() {
        let t = Temp::new("denied", &["a", "closed/b", "open/c"]);
        let mut found = 0;
        let options = BranchOptions::default();
        let scan = walk(&Denies, &t.0, &options, &mut |_| {
            found += 1;
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!((found, scan.folders, scan.unreadable), (2, 2, 1));
        assert!(scan.first_error.unwrap().starts_with("closed: "));
        let mut found = 0;
        walk(&Denies, &t.0, &options, &mut |_| {
            found += 1;
            ControlFlow::Break(())
        })
        .unwrap();
        assert_eq!(found, 1);
        let counted = contents(&Denies, &t.0, 4096, &mut |_| true).unwrap();
        assert_eq!((counted.files, counted.folders), (2, 2));
        assert_eq!((counted.bytes, counted.unreadable), (7, 1));
        assert_eq!(counted.on_disk, 8192);
        assert_eq!(contents(&Denies, &t.0, 0, &mut |_| false), None);
        assert!(
            walk(&StdEnumerator, &t.0.join("none"), &options, &mut |_| {
                ControlFlow::Continue(())
            })
            .is_err()
        );
    }
}
