//! Does what the multi-rename preview showed, and takes it back.
//!
//! Everything is checked again right before the first rename; when anything
//! is in the way nothing is renamed. No rename ever replaces a file: if one
//! turns up later, that item keeps its name. Names that go round (a swap)
//! use a temporary name and are done completely or put back.
//!
//! Each step is written down first (see `journal`), so that after a crash
//! the items can be found and get their old names again.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, UNIX_EPOCH};

use crate::jobs::job::{FileId, FileOps, JobError};
use crate::jobs::journal::{Journal, Record, Task};
use crate::jobs::plan::Stamp;
use crate::jobs::rename::{self, Check, Group, Item, Move};
use crate::panel::loader::Waker;
use crate::remote::device::{self, Shown};
use crate::remote::sftp::carry::is_lost;

/// What tells whether something is still the item it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    pub is_folder: bool,
    pub stamp: Stamp,
    pub id: Option<FileId>,
}

impl Known {
    pub(crate) fn read(ops: &dyn FileOps, path: &Path) -> io::Result<Option<Known>> {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        Ok(ops.stat(folder, name)?.map(|entry| Known {
            is_folder: entry.is_dir(),
            stamp: Stamp::of(&entry),
            id: ops.identity(path).ok().and_then(|(_, id)| id),
        }))
    }

    /// By identity, so that an edited file is still the same one. Where the
    /// drive has none, by size and time.
    pub(crate) fn is_still(&self, now: &Known) -> bool {
        self.is_folder == now.is_folder
            && match (self.id, now.id) {
                (Some(then), Some(now)) => then == now,
                _ => self.is_folder || self.stamp == now.stamp,
            }
    }

    /// For the journal.
    pub(crate) fn to_text(self) -> String {
        let time = self
            .stamp
            .modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or("-".to_owned(), |d| d.as_nanos().to_string());
        let id = self.id.map_or("-".to_owned(), |(volume, id)| {
            format!("{volume:x}:{:x}", u128::from_be_bytes(id))
        });
        let kind = if self.is_folder { "folder" } else { "file" };
        format!("{kind} {} {time} {id}", self.stamp.size)
    }

    pub(crate) fn parse(text: &str) -> Option<Known> {
        let fields: Vec<&str> = text.split(' ').collect();
        let [kind, size, time, id] = fields[..] else {
            return None;
        };
        let modified = match time {
            "-" => None,
            _ => {
                let nanos: u64 = time.parse().ok()?;
                Some(UNIX_EPOCH + Duration::from_nanos(nanos))
            }
        };
        let id = match id.split_once(':') {
            Some((volume, id)) => Some((
                u64::from_str_radix(volume, 16).ok()?,
                u128::from_str_radix(id, 16).ok()?.to_be_bytes(),
            )),
            None => None,
        };
        Some(Known {
            is_folder: kind == "folder",
            stamp: Stamp {
                size: size.parse().ok()?,
                modified,
            },
            id,
        })
    }
}

/// An item that has a new name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    pub from: PathBuf,
    pub to: PathBuf,
    /// `None` when a damaged record does not say.
    pub known: Option<Known>,
}

/// What to do: each item with its new name, and what it must be.
#[derive(Debug, Clone)]
pub struct Work {
    pub items: Vec<Item>,
    pub names: Vec<String>,
    expected: Vec<Option<Known>>,
}

impl Work {
    pub fn new(items: Vec<Item>, names: Vec<String>) -> Work {
        let expected = vec![None; items.len()];
        Work {
            items,
            names,
            expected,
        }
    }

    /// Gives the old names back.
    pub fn undo(renamed: &[Renamed]) -> Work {
        let name = |path: &Path| {
            let name = path.file_name().unwrap_or_default();
            name.to_string_lossy().into_owned()
        };
        Work {
            items: renamed
                .iter()
                .map(|r| Item {
                    path: r.to.clone(),
                    is_folder: r.known.is_some_and(|k| k.is_folder),
                    size: 0,
                    modified: None,
                })
                .collect(),
            names: renamed.iter().map(|r| name(&r.from)).collect(),
            expected: renamed.iter().map(|r| r.known).collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// What was in the way. When not empty, nothing was renamed.
    pub problems: Vec<(PathBuf, String)>,
    pub renamed: Vec<Renamed>,
    pub failed: Vec<(PathBuf, String)>,
    /// Items not reached, after a failure they depended on or a stop.
    pub not_done: usize,
    pub cancelled: bool,
    /// Items that could not be put back, and where they are now.
    pub misplaced: Vec<(PathBuf, PathBuf)>,
}

impl Outcome {
    pub fn is_clean(&self) -> bool {
        let Outcome {
            problems,
            failed,
            misplaced,
            not_done,
            ..
        } = self;
        problems.is_empty() && failed.is_empty() && misplaced.is_empty() && *not_done == 0
    }

    /// What went wrong, for a message; empty when nothing did.
    pub fn text(&self) -> String {
        const SHOWN: usize = 10;
        let list = |title: &str, lines: Vec<String>| {
            if lines.is_empty() {
                return String::new();
            }
            let mut text = format!("{title}\n");
            for line in lines.iter().take(SHOWN) {
                text.push_str(&format!("{line}\n"));
            }
            if lines.len() > SHOWN {
                text.push_str(&format!("and {} more\n", lines.len() - SHOWN));
            }
            text.push('\n');
            text
        };
        let reasons = |all: &[(PathBuf, String)]| {
            all.iter()
                .map(|(path, why)| format!("{}: {why}", path.shown()))
                .collect()
        };
        let mut text = list("Nothing was renamed:", reasons(&self.problems));
        text += &list("Could not be renamed:", reasons(&self.failed));
        let misplaced = self.misplaced.iter();
        text += &list(
            "These could not be put back and have another name now:",
            misplaced
                .map(|(old, now)| format!("{} is now {}", old.shown(), now.shown()))
                .collect(),
        );
        if self.not_done > 0 {
            text += &format!("Not renamed: {}.\n", self.not_done);
        }
        text.trim_end().to_owned()
    }
}

#[derive(Debug, Default)]
struct Shared {
    cancel: AtomicBool,
    done: AtomicUsize,
    outcome: Mutex<Option<Outcome>>,
}

/// A running rename.
#[derive(Debug)]
pub struct RenameJob {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl RenameJob {
    /// `waker` is called once, at the end. `records` is the folder for the
    /// journal and `root` the folder it names.
    pub fn start(
        work: Work,
        ops: Arc<dyn FileOps>,
        records: Option<PathBuf>,
        root: PathBuf,
        waker: Waker,
    ) -> io::Result<RenameJob> {
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        let thread = thread::Builder::new()
            .name("rename".to_owned())
            .spawn(move || {
                let outcome = run(
                    &work,
                    &*ops,
                    records.as_deref(),
                    &root,
                    &theirs.cancel,
                    &theirs.done,
                );
                *theirs.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
                waker();
            })?;
        Ok(RenameJob {
            shared,
            thread: Some(thread),
        })
    }

    /// Stops after the present item, or the present round of names.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    /// Renames done so far.
    pub fn done(&self) -> usize {
        self.shared.done.load(Ordering::Relaxed)
    }

    pub fn outcome(&self) -> Option<Outcome> {
        self.shared
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
}

impl Drop for RenameJob {
    /// Waits, so that the program cannot end in the middle of a rename.
    fn drop(&mut self) {
        self.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Renames now, on this thread.
pub fn run(
    work: &Work,
    ops: &dyn FileOps,
    records: Option<&Path>,
    root: &Path,
    cancel: &AtomicBool,
    done: &AtomicUsize,
) -> Outcome {
    let mut outcome = Outcome::default();
    let folders = rename::read_folders(ops, &work.items);
    let proposed: Vec<_> = work.names.iter().cloned().map(Ok).collect();
    let checks = rename::check(&work.items, &proposed, Some(&folders));
    let mut known = Vec::with_capacity(work.items.len());
    let current = |path: &Path| {
        if !device::abilities(path).far {
            return Known::read(ops, path);
        }
        // The folder was listed just now.
        let folder = path.parent().and_then(|folder| folders.get(folder));
        let name = path.file_name().and_then(|name| name.to_str());
        Ok(folder.zip(name).and_then(|(f, n)| f.known.get(n).copied()))
    };
    for ((item, check), expected) in work.items.iter().zip(checks).zip(&work.expected) {
        let mut now = None;
        let problem = match check {
            Check::Same => None,
            Check::Problem(text) => Some(text),
            Check::Waiting => Some("Its folder was not read".to_owned()),
            Check::Ready => match current(&item.path) {
                Err(error) => Some(JobError::from(error).to_string()),
                Ok(None) => Some("It is not there any more".to_owned()),
                Ok(Some(found)) => {
                    now = Some(found);
                    let same = match expected {
                        Some(expected) => expected.is_still(&found),
                        None => item.is_folder == found.is_folder,
                    };
                    (!same).then(|| "Something else has this name now".to_owned())
                }
            },
        };
        known.push(now);
        if let Some(problem) = problem {
            outcome.problems.push((item.path.clone(), problem));
        }
    }
    if !outcome.problems.is_empty() {
        return outcome;
    }
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let tag = format!(
        "{:x}-r{:x}",
        std::process::id(),
        NUMBER.fetch_add(1, Ordering::Relaxed)
    );
    // Unlike the names of unfinished copies, which may be deleted.
    let groups = rename::order(&work.items, &work.names, &folders, |i| {
        format!("~fn-{tag}-name{i:x}.tmp")
    });
    let steps = groups.iter().map(|g| g.moves.len()).sum();
    if steps == 0 {
        return outcome;
    }
    let journal = records.and_then(|dir| {
        let record = Record {
            dir: dir.to_path_buf(),
            task: Task::Rename,
            from: root.to_path_buf(),
            to: root.to_path_buf(),
        };
        Journal::create(&record, &tag, steps).ok()
    });
    let mut runner = Runner {
        ops,
        known: &known,
        journal,
        step: 0,
        done,
        lost: false,
    };
    for group in &groups {
        let items = group.moves.len() - usize::from(group.cycle);
        if group.cycle {
            if runner.lost || cancel.load(Ordering::Relaxed) {
                outcome.not_done += items;
            } else {
                runner.cycle(group, work, &mut outcome);
            }
            continue;
        }
        let mut stopped = false;
        for one in &group.moves {
            if stopped || runner.lost || cancel.load(Ordering::Relaxed) {
                outcome.not_done += 1;
                continue;
            }
            match runner.rename(one, false) {
                Ok(()) => outcome.renamed.push(Renamed {
                    from: one.from.clone(),
                    to: one.to.clone(),
                    known: known[one.item],
                }),
                Err(error) => {
                    outcome.failed.push((one.from.clone(), error));
                    // The next ones wait for the name this one keeps.
                    stopped = true;
                }
            }
        }
    }
    outcome.cancelled = cancel.load(Ordering::Relaxed) && outcome.not_done > 0;
    if let Some(journal) = runner.journal {
        // With items under temporary names the record is still needed.
        if outcome.misplaced.is_empty() {
            journal.close();
        }
    }
    outcome
}

struct Runner<'a> {
    ops: &'a dyn FileOps,
    known: &'a [Option<Known>],
    journal: Option<Journal>,
    step: usize,
    done: &'a AtomicUsize,
    /// The server does not answer any more, so nothing else is tried.
    lost: bool,
}

impl Runner<'_> {
    fn rename(&mut self, one: &Move, back: bool) -> Result<(), String> {
        if self.lost {
            return Err("The server does not answer".to_owned());
        }
        let (from, to) = if back {
            (&one.to, &one.from)
        } else {
            (&one.from, &one.to)
        };
        if let Some(journal) = &mut self.journal {
            // Without its line in the record the step is not begun.
            journal
                .begin_rename(self.step, from, to, self.known[one.item])
                .map_err(|e| format!("The record cannot be written: {e}"))?;
        }
        self.step += 1;
        let result = match self.ops.rename(from, to, false) {
            Err(error) if device::abilities(from).far && is_lost(&error) => {
                self.after_a_break(from, to, error)
            }
            result => result,
        };
        if self.lost {
            // The step stays open in the record: nobody knows how it ended.
            return Err("The connection was lost. It has its old name or the new one".to_owned());
        }
        if let Some(journal) = &mut self.journal {
            let _ = journal.end(self.step - 1, result.is_ok());
        }
        if result.is_ok() && !back {
            self.done.fetch_add(1, Ordering::Relaxed);
        }
        result.map_err(|e| JobError::from(e).to_string())
    }

    /// The answer to a rename did not arrive: looks whether it was done, and
    /// otherwise does it again, once.
    fn after_a_break(&mut self, from: &Path, to: &Path, error: io::Error) -> io::Result<()> {
        let there = |path: &Path| match (path.parent(), path.file_name()) {
            (Some(folder), Some(name)) => self.ops.stat(folder, name).map(|found| found.is_some()),
            _ => Ok(false),
        };
        let result = match there(from).and_then(|old| Ok((old, there(to)?))) {
            Ok((true, false)) => self.ops.rename(from, to, false),
            Ok((false, true)) => Ok(()),
            Ok(_) => Err(error),
            Err(error) => Err(error),
        };
        self.lost = result.as_ref().is_err_and(is_lost);
        result
    }

    fn cycle(&mut self, group: &Group, work: &Work, outcome: &mut Outcome) {
        for (at, one) in group.moves.iter().enumerate() {
            let Err(error) = self.rename(one, false) else {
                continue;
            };
            let failed = &work.items[one.item].path;
            outcome.failed.push((failed.clone(), error));
            outcome.not_done += group.moves.len() - 2;
            let mut stuck = false;
            for earlier in group.moves[..at].iter().rev() {
                // Once one cannot go back, its name keeps the others.
                stuck = stuck || self.rename(earlier, true).is_err();
                if stuck {
                    let old = work.items[earlier.item].path.clone();
                    outcome.misplaced.push((old, earlier.to.clone()));
                }
            }
            return;
        }
        let first = group.moves[0].item;
        for one in &group.moves[1..] {
            outcome.renamed.push(Renamed {
                from: if one.item == first {
                    group.moves[0].from.clone()
                } else {
                    one.from.clone()
                },
                to: one.to.clone(),
                known: self.known[one.item],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::job::{Keep, Losses};
    use crate::jobs::journal;
    use crate::panel::entry::Entry;
    use crate::panel::loader::{Enumerator, StdEnumerator};
    use crate::testing::FolderDevice;
    use std::ffi::OsStr;
    use std::fs;
    use std::ops::ControlFlow;
    use std::time::SystemTime;

    /// Std operations; `hook` may fail a rename or change files before it.
    struct Ops<F>(F);

    impl<F: Send + Sync + 'static> Enumerator for Ops<F> {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            if device::is_on(dir) {
                return device::enumerate(dir, sink);
            }
            StdEnumerator.enumerate(dir, sink)
        }
        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            if device::is_on(dir) {
                return device::stat(&dir.join(name));
            }
            StdEnumerator.stat(dir, name)
        }
    }

    impl<F: Fn(&str) -> io::Result<()> + Send + Sync + 'static> FileOps for Ops<F> {
        fn rename(&self, source: &Path, target: &Path, _replace: bool) -> io::Result<()> {
            let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
            (self.0)(&format!("{}>{}", name(source), name(target)))?;
            if device::is_on(source) {
                return device::rename(source, target, false);
            }
            let case_only = name(source).to_lowercase() == name(target).to_lowercase();
            if !case_only && fs::symlink_metadata(target).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(source, target)
        }
        /// What a file holds tells it from the others.
        fn identity(&self, path: &Path) -> io::Result<(u32, Option<FileId>)> {
            let text = fs::read(path)?;
            let mut id = [0; 16];
            for (to, from) in id.iter_mut().zip(text) {
                *to = from;
            }
            Ok((1, Some((1, id))))
        }
        fn copy_file(
            &self,
            _: &Path,
            _: &Path,
            _: bool,
            _: Keep,
            _: &mut dyn FnMut(u64) -> bool,
        ) -> io::Result<Losses> {
            unreachable!()
        }
        fn hard_link(&self, _: &Path, _: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn copy_link(&self, _: &Path, _: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn finish_folder(
            &self,
            _: &Path,
            _: &Path,
            _: Option<SystemTime>,
            _: Keep,
        ) -> io::Result<Losses> {
            unreachable!()
        }
        fn remove_file(&self, _: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn remove_folder(&self, _: &Path) -> io::Result<()> {
            unreachable!()
        }
        fn remove_link(&self, _: &Path) -> io::Result<()> {
            unreachable!()
        }
    }

    struct Temp(PathBuf);

    impl Temp {
        /// Files that hold their own names.
        fn new(name: &str, files: &[&str]) -> Temp {
            let dir = crate::testing::temp_root()
                .join(format!("ferrum-rename-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for file in files {
                let path = dir.join("d").join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, file).unwrap();
            }
            Temp(dir)
        }

        fn at(&self, name: &str) -> PathBuf {
            self.0.join("d").join(name)
        }

        /// `now=content` of every file in the folder.
        fn show(&self) -> String {
            let mut all: Vec<String> = fs::read_dir(self.0.join("d"))
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.is_file())
                .map(|p| {
                    let name = p.file_name().unwrap().to_string_lossy().into_owned();
                    format!("{name}={}", fs::read_to_string(&p).unwrap())
                })
                .collect();
            all.sort();
            all.join(" ")
        }

        fn work(&self, pairs: &[(&str, &str)]) -> Work {
            let items = pairs
                .iter()
                .map(|(old, _)| Item {
                    path: self.at(old),
                    is_folder: self.at(old).is_dir(),
                    size: 0,
                    modified: None,
                })
                .collect();
            Work::new(items, pairs.iter().map(|(_, new)| (*new).into()).collect())
        }

        fn run(&self, work: &Work, ops: &dyn FileOps, cancel: &AtomicBool) -> Outcome {
            let records = self.0.join("jobs");
            let done = AtomicUsize::new(0);
            run(work, ops, Some(&records), &self.0.join("d"), cancel, &done)
        }

        fn records(&self) -> usize {
            fs::read_dir(self.0.join("jobs")).map_or(0, Iterator::count)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fine(_: &str) -> io::Result<()> {
        Ok(())
    }

    static GO: AtomicBool = AtomicBool::new(false);

    #[test]
    fn swaps_cycles_chains_and_case_changes_and_back() {
        let t = Temp::new(
            "all",
            &["a", "b", "1", "2", "3", "c1", "c2", "case", "sub/a"],
        );
        let before = t.show();
        let work = t.work(&[
            ("a", "b"),
            ("b", "a"),
            ("1", "2"),
            ("2", "3"),
            ("3", "1"),
            ("c1", "c2"),
            ("c2", "c3"),
            ("case", "CASE"),
            ("sub/a", "b"),
            ("sub", "Sub"),
        ]);
        // `sub` after what is inside it would break the paths, so the
        // caller never gives both; take it out here.
        let mut work = work;
        work.items.pop();
        work.names.pop();
        let outcome = t.run(&work, &Ops(fine), &GO);
        assert!(outcome.is_clean(), "{}", outcome.text());
        assert_eq!(outcome.renamed.len(), 9);
        assert_eq!(t.show(), "1=3 2=1 3=2 CASE=case a=b b=a c2=c1 c3=c2");
        assert!(t.at("sub/b").exists());
        assert_eq!(t.records(), 0);
        let outcome = t.run(&Work::undo(&outcome.renamed), &Ops(fine), &GO);
        assert!(outcome.is_clean(), "{}", outcome.text());
        assert_eq!(t.show(), before);
    }

    #[test]
    fn anything_in_the_way_stops_all_of_it() {
        let t = Temp::new("way", &["a", "b", "c"]);
        let work = t.work(&[("a", "x"), ("b", "y")]);
        fs::write(t.at("y"), "new").unwrap();
        let outcome = t.run(&work, &Ops(fine), &GO);
        assert_eq!(outcome.problems.len(), 1);
        assert!(outcome.text().starts_with("Nothing was renamed"));
        fs::remove_file(t.at("y")).unwrap();
        fs::remove_file(t.at("a")).unwrap();
        assert_eq!(t.run(&work, &Ops(fine), &GO).problems.len(), 1);
        assert_eq!(t.show(), "b=b c=c");
        // A file that turns up after the check is not replaced.
        let late = t.at("z");
        let hook = move |_: &str| fs::write(&late, "late");
        let outcome = t.run(&t.work(&[("b", "z"), ("c", "b")]), &Ops(hook), &GO);
        assert_eq!((outcome.failed.len(), outcome.not_done), (1, 1));
        assert_eq!(t.show(), "b=b c=c z=late");
    }

    #[test]
    fn undo_refuses_when_something_else_is_there() {
        let t = Temp::new("undo", &["a", "b"]);
        let done = t.run(&t.work(&[("a", "x"), ("b", "y")]), &Ops(fine), &GO);
        fs::write(t.at("x"), "another file").unwrap();
        let undo = Work::undo(&done.renamed);
        let outcome = t.run(&undo, &Ops(fine), &GO);
        assert_eq!(
            outcome.problems,
            [(t.at("x"), "Something else has this name now".into())]
        );
        assert_eq!(t.show(), "x=another file y=b");
        // Its old name was taken meanwhile.
        let undo = Work::undo(&done.renamed[1..]);
        fs::write(t.at("b"), "new b").unwrap();
        assert_eq!(t.run(&undo, &Ops(fine), &GO).problems.len(), 1);
        assert_eq!(t.show(), "b=new b x=another file y=b");
    }

    #[test]
    fn a_cycle_is_done_completely_or_put_back() {
        let t = Temp::new("cycle", &["1", "2", "3"]);
        let work = t.work(&[("1", "2"), ("2", "3"), ("3", "1")]);
        // Fails at each of its steps in turn.
        for fail in 0..4 {
            let count = AtomicUsize::new(0);
            let hook = move |_: &str| {
                if count.fetch_add(1, Ordering::Relaxed) == fail {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(())
                }
            };
            let outcome = t.run(&work, &Ops(hook), &GO);
            assert_eq!((outcome.failed.len(), outcome.not_done), (1, 2));
            assert!(outcome.misplaced.is_empty() && outcome.renamed.is_empty());
            assert_eq!(t.show(), "1=1 2=2 3=3", "step {fail}");
            assert_eq!(t.records(), 0);
        }
        // A stop asked for during a cycle waits for its end.
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let hook = move |_: &str| {
            stop.store(true, Ordering::Relaxed);
            Ok(())
        };
        let outcome = t.run(&work, &Ops(hook), &cancel);
        assert!(outcome.is_clean() && !outcome.cancelled);
        assert_eq!(t.show(), "1=3 2=1 3=2");
    }

    #[test]
    fn a_stop_leaves_the_rest_alone() {
        let t = Temp::new("stop", &["a", "b", "c"]);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let hook = move |_: &str| {
            stop.store(true, Ordering::Relaxed);
            Ok(())
        };
        let work = t.work(&[("a", "x"), ("b", "y"), ("c", "z")]);
        let outcome = t.run(&work, &Ops(hook), &cancel);
        assert!(outcome.cancelled);
        assert_eq!((outcome.renamed.len(), outcome.not_done), (1, 2));
        assert_eq!(t.show(), "b=b c=c x=a");
    }

    #[test]
    fn after_a_crash_the_old_names_can_come_back() {
        let t = Temp::new("crash", &["1", "2", "3", "z"]);
        let work = t.work(&[("z", "y"), ("1", "2"), ("2", "3"), ("3", "1")]);
        // As if the program died before, during or after each step.
        for stop in 0..5 {
            for after in [false, true] {
                let done = AtomicUsize::new(0);
                let known: Vec<_> = work
                    .items
                    .iter()
                    .map(|i| Known::read(&Ops(fine), &i.path).unwrap())
                    .collect();
                let folders = rename::read_folders(&Ops(fine), &work.items);
                let groups = rename::order(&work.items, &work.names, &folders, |i| {
                    format!("~fn-9-name{i}.tmp")
                });
                let record = Record {
                    dir: t.0.join("jobs"),
                    task: Task::Rename,
                    from: t.0.join("d"),
                    to: t.0.join("d"),
                };
                let mut runner = Runner {
                    ops: &Ops(fine),
                    known: &known,
                    journal: Some(Journal::create(&record, "9", 5).unwrap()),
                    step: 0,
                    done: &done,
                    lost: false,
                };
                let moves: Vec<_> = groups.iter().flat_map(|g| &g.moves).collect();
                for one in &moves[..stop] {
                    runner.rename(one, false).unwrap();
                }
                let one = moves[stop];
                let journal = runner.journal.as_mut().unwrap();
                journal
                    .begin_rename(stop, &one.from, &one.to, known[one.item])
                    .unwrap();
                if after {
                    fs::rename(&one.from, &one.to).unwrap();
                }
                drop(runner);

                let mut found = journal::interrupted(&record.dir);
                let job = found.remove(0);
                assert!(job.temporary.is_empty(), "never offered for deletion");
                let renamed = job.renamed(&Ops(fine));
                let outcome = t.run(&Work::undo(&renamed), &Ops(fine), &GO);
                assert!(outcome.is_clean(), "{stop} {after}: {}", outcome.text());
                assert_eq!(t.show(), "1=1 2=2 3=3 z=z", "{stop} {after}");
                assert!(job.renamed(&Ops(fine)).is_empty(), "nothing left to undo");
                job.dismiss(false);
            }
        }
    }

    fn on_server(server: &FolderDevice, pairs: &[(&str, &str)]) -> Work {
        let home = server.root().join("Storage");
        let item = |name: &str| Item {
            path: home.join(name),
            is_folder: false,
            size: 0,
            modified: None,
        };
        let items = pairs.iter().map(|(old, _)| item(old)).collect();
        Work::new(items, pairs.iter().map(|(_, new)| (*new).into()).collect())
    }

    #[test]
    fn items_on_a_server_get_names_and_give_them_back() {
        let t = Temp::new("server", &[]);
        let server = FolderDevice::serve("rename-server");
        for name in ["1", "2", "a"] {
            server.put(&format!("Storage/{name}"), name);
        }
        let before = server.files();
        let work = on_server(&server, &[("1", "2"), ("2", "1"), ("a", "b")]);
        let outcome = t.run(&work, &Ops(fine), &GO);
        assert!(outcome.is_clean(), "{}", outcome.text());
        assert_eq!(
            server.files(),
            ["Storage/1=2", "Storage/2=1", "Storage/b=a"]
        );
        let undo = Work::undo(&outcome.renamed);
        let outcome = t.run(&undo, &Ops(fine), &GO);
        assert!(outcome.is_clean(), "{}", outcome.text());
        assert_eq!(server.files(), before);
        // Another file with that name now.
        let done = t.run(&on_server(&server, &[("a", "b")]), &Ops(fine), &GO);
        server.put("Storage/b", "something else");
        let outcome = t.run(&Work::undo(&done.renamed), &Ops(fine), &GO);
        assert_eq!(outcome.problems.len(), 1);
        assert!(outcome.text().contains("ssh://rename-server/Storage/b: "));
    }

    #[test]
    fn a_lost_connection_leaves_nothing_in_doubt_that_can_be_known() {
        let t = Temp::new("lost", &[]);
        let server = FolderDevice::serve("rename-lost");
        let home = server.root().join("Storage");
        let broken = || io::Error::from(io::ErrorKind::ConnectionAborted);
        for done_before in [false, true] {
            server.put("Storage/a", "a");
            server.put("Storage/c", "c");
            let work = on_server(&server, &[("a", "b"), ("c", "d")]);
            let (home, first) = (home.clone(), AtomicBool::new(true));
            let hook = move |step: &str| {
                if step != "a>b" || !first.swap(false, Ordering::Relaxed) {
                    return Ok(());
                }
                if done_before {
                    device::rename(&home.join("a"), &home.join("b"), false)?;
                }
                Err(broken())
            };
            let outcome = t.run(&work, &Ops(hook), &GO);
            assert!(outcome.is_clean(), "{}", outcome.text());
            assert_eq!(server.files(), ["Storage/b=a", "Storage/d=c"]);
            for name in ["b", "d"] {
                device::remove(&home_of(&server).join(name)).unwrap();
            }
        }
        // It does not come back: nothing else is tried, and the record says
        // what was done.
        for name in ["1", "a", "c"] {
            server.put(&format!("Storage/{name}"), name);
        }
        let work = on_server(&server, &[("1", "2"), ("a", "b"), ("c", "d")]);
        let hook = move |step: &str| match step {
            "1>2" => Ok(()),
            _ => Err(broken()),
        };
        let outcome = t.run(&work, &Ops(hook), &GO);
        assert_eq!((outcome.renamed.len(), outcome.failed.len()), (1, 1));
        assert_eq!(outcome.not_done, 1);
        assert_eq!(t.records(), 0);
        assert_eq!(
            server.files(),
            ["Storage/2=1", "Storage/a=a", "Storage/c=c"]
        );
    }

    #[test]
    fn a_crash_while_renaming_on_a_server_is_told_without_asking_it() {
        let t = Temp::new("told", &[]);
        let home = &device::root_at(device::Kind::Ssh, "gone").join("home");
        let record = Record {
            dir: t.0.join("jobs"),
            task: Task::Rename,
            from: home.to_path_buf(),
            to: home.to_path_buf(),
        };
        let mut journal = Journal::create(&record, "9", 2).unwrap();
        let step = |from: &str, to: &str| (home.join(from), home.join(to));
        let (from, to) = step("a", "b");
        journal.begin_rename(0, &from, &to, None).unwrap();
        journal.end(0, true).unwrap();
        let (from, to) = step("c", "d");
        journal.begin_rename(1, &from, &to, None).unwrap();
        drop(journal);
        let job = journal::interrupted(&record.dir).remove(0);
        let renamed = job.renamed(&Ops(|_: &str| unreachable!()));
        assert_eq!(renamed.len(), 1);
        let text = job.text(&renamed, |_| "now".to_owned());
        assert!(text.contains("Folder: ssh://gone/home"), "{text}");
        assert!(
            text.contains("a is now b") && text.contains("c or d"),
            "{text}"
        );
        job.dismiss(false);
    }

    fn home_of(server: &FolderDevice) -> PathBuf {
        server.root().join("Storage")
    }

    #[test]
    fn identities_survive_the_record() {
        let known = Known {
            is_folder: false,
            stamp: Stamp {
                size: 7,
                modified: Some(UNIX_EPOCH + Duration::from_nanos(1_700_000_000_123_456_700)),
            },
            id: Some((0xabc, [1; 16])),
        };
        assert_eq!(Known::parse(&known.to_text()), Some(known));
        let edited = Known {
            stamp: Stamp {
                size: 8,
                modified: None,
            },
            ..known
        };
        assert!(known.is_still(&edited));
        let other = Known {
            id: Some((0xabc, [2; 16])),
            ..known
        };
        assert!(!known.is_still(&other));
        let without = Known { id: None, ..known };
        assert_eq!(Known::parse(&without.to_text()), Some(without));
        assert!(!without.is_still(&Known { id: None, ..edited }));
    }
}
