//! Archives as folders. `D:\files\a.zip\docs` is folder `docs` in the
//! archive `a.zip`; [`Archives`] lists such places like any other.
//!
//! These are not paths of the file system. The panel knows when it shows
//! one (`Panel::in_archive`), and the frontend offers no file operation
//! there that would take it for one.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::entry::Entry;
use crate::job::{FileId, FileOps, Keep, Losses};
use crate::loader::Enumerator;
use crate::plan::Stamp;
use crate::zip::{Archive, Content, LocalTime, Member};

/// Archives whose index is kept.
const KEPT: usize = 4;

/// Whether a file of this name opens like a folder.
pub fn is_archive_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.len() > 4 && name.to_lowercase().ends_with(".zip")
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
    candidates(path).next().is_some()
}

/// The archive that `path` is, or is in, and the place inside. Looks at the
/// disk, though only for paths with an archive's name in them.
pub fn locate(path: &Path) -> Option<(PathBuf, PathBuf)> {
    candidates(path).find(|(archive, _)| archive.is_file())
}

/// What the panel should know about an archive it shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inside {
    /// Members that are not shown, and why.
    pub note: Option<String>,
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
        }
    }

    /// The archive's index, read again only when the file has changed.
    fn index(&self, path: &Path) -> io::Result<Arc<Archive>> {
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
        let archive = Arc::new(Archive::open(path, self.local)?);
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if open.len() >= KEPT {
            open.remove(0);
        }
        open.push(archive.clone());
        Ok(archive)
    }

    /// File `inside` the archive.
    fn find(&self, archive: &Path, inside: &Path) -> io::Result<(Arc<Archive>, Member, Entry)> {
        let archive = self.index(archive)?;
        let found = archive.member(inside).zip(archive.entry(inside));
        let (member, entry) = found.ok_or_else(missing)?;
        Ok((archive, member, entry))
    }

    /// Prepares reading the file at `path` inside an archive; see
    /// [`Content::prepare`].
    pub fn content(&self, path: &Path, cancel: &AtomicBool) -> io::Result<Content> {
        let (archive, inside) = locate(path).ok_or_else(missing)?;
        let (archive, member, _) = self.find(&archive, &inside)?;
        Content::prepare(&archive, &member, cancel)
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

    fn inside_archive(&self, dir: &Path) -> Option<Inside> {
        let (archive, _) = locate(dir)?;
        // An archive that cannot be read fails when it is listed.
        let note = self.index(&archive).ok().and_then(|a| a.note());
        Some(Inside { note })
    }
}

/// File operations whose sources may be in archives, for copying out of
/// them. Nothing in an archive can be changed.
#[derive(Debug)]
pub struct Extracting<O> {
    pub ops: O,
    pub archives: Arc<Archives>,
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
        let mut done = 0;
        Content::unpack(&archive, &member, false, &mut |piece| {
            file.write_all(piece)?;
            done += piece.len() as u64;
            if progress(done) {
                Ok(())
            } else {
                Err(io::Error::other("Stopped."))
            }
        })?;
        if durable {
            file.sync_all()?;
        }
        drop(file);
        self.ops.finish_unpacked(&path, staged, &entry)
    }

    fn archived(&self, path: &Path) -> io::Result<Option<Stamp>> {
        let Some((archive, inside)) = within(path) else {
            return Ok(None);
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
            return Ok(None);
        };
        let (archive, member, _) = self.archives.find(&archive, &inside)?;
        let mut copy = File::open(copy)?;
        let mut theirs = Vec::new();
        let mut same = true;
        Content::unpack(&archive, &member, false, &mut |piece| {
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
    use crate::branch::BranchOptions;
    use crate::job::tests as job;
    use crate::job::{Answer, JobError, Report, Verify};
    use crate::loader::{Side, StdEnumerator, Waker};
    use crate::navigator::{Command, Navigator};
    use crate::panel::{LoadState, Row};
    use crate::plan::{
        Choice, Destination, Links, Operation, Plan, Planner, Reason, Request, Unpack,
    };
    use crate::zip::build::{Zip, spec};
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
            Extracting {
                ops: job::ops(|_, _| Ok(())),
                archives: self.archives.clone(),
            }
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
        assert!(report.is_clean(), "{}", report.text());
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
        assert!(report.text().contains("checksum"), "{}", report.text());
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
