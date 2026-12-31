//! Carrying out what was reviewed in a comparison (see [`crate::sync`]).
//!
//! A [`Plan`] holds the rows' actions with sizes and dates from the
//! comparison. [`Plan::steps`] turns it into steps for a [`Job`], which
//! compares every item with those once more just before it acts: what
//! changed meanwhile is reported, and neither overwritten nor deleted.
//!
//! Copies come first and deletions last, so that a job that is stopped or
//! fails has deleted nothing it need not have.
//!
//! [`Job`]: crate::jobs::job::Job

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::jobs::plan::{Inside, NodeKind, Stamp, Step, Steps};
use crate::remote::device::{self, Shown};
use crate::remote::servers;
use crate::sync::{Meta, Row, State, Totals};
use crate::text::{group_digits, human_bytes};

#[derive(Debug, Clone)]
struct Copy {
    source: PathBuf,
    target: PathBuf,
    kind: NodeKind,
    stamp: Stamp,
    replace: Option<Stamp>,
}

#[derive(Debug, Clone)]
struct Delete {
    target: PathBuf,
    kind: NodeKind,
    stamp: Stamp,
    inside: Vec<Inside>,
}

/// What is to be done to two folder trees. Sides are left, right.
#[derive(Debug, Clone)]
pub struct Plan {
    roots: [PathBuf; 2],
    totals: Totals,
    /// By the side that changes, in the order of the rows.
    copies: [Vec<Copy>; 2],
    deletes: Vec<Delete>,
    replaced: usize,
    /// Files that are replaced although they are the newer ones.
    newer: usize,
}

/// A file that a synchronization copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sent {
    source: Stamp,
    /// The file that it replaced.
    before: Option<Stamp>,
}

/// The files that a synchronization copied, by the side they went to and the
/// path there. Not every server can be told what date a file has. Then only
/// this says that the two are the same.
#[derive(Debug, Clone, Default)]
pub struct Copied(HashMap<(usize, PathBuf), Sent>);

impl Copied {
    /// Whether these two of the same size, with paths as on each side, are a
    /// file and its copy.
    pub(crate) fn has(&self, paths: &[PathBuf; 2], stamps: [Stamp; 2]) -> bool {
        [0, 1].into_iter().any(|to| {
            let sent = self.0.get(&(to, paths[to].clone()));
            sent.is_some_and(|sent| {
                sent.source == stamps[1 - to]
                    && sent.source.size == stamps[to].size
                    && sent.before != Some(stamps[to])
            })
        })
    }
}

/// The steps for a job, and what is left out because its folder changed.
#[derive(Debug, Default)]
pub struct Ready {
    pub steps: Steps,
    pub left_out: Vec<(PathBuf, String)>,
}

pub(crate) fn kind(meta: &Meta) -> NodeKind {
    match meta {
        Meta { is_link: true, .. } => NodeKind::Link,
        Meta {
            is_folder: true, ..
        } => NodeKind::Folder,
        _ => NodeKind::File,
    }
}

pub(crate) fn stamp(meta: &Meta) -> Stamp {
    Stamp {
        size: meta.size,
        modified: meta.modified,
    }
}

impl Plan {
    pub(crate) fn new(roots: [PathBuf; 2], totals: Totals) -> Self {
        Self {
            roots,
            totals,
            copies: Default::default(),
            deletes: Vec::new(),
            replaced: 0,
            newer: 0,
        }
    }

    pub(crate) fn copy(&mut self, row: &Row, to: usize) {
        let from = 1 - to;
        let Some(meta) = &row.sides[from] else {
            return;
        };
        let replace = row.sides[to].as_ref().map(stamp);
        self.replaced += usize::from(replace.is_some());
        self.newer += usize::from(row.state == State::Newer(to));
        self.copies[to].push(Copy {
            source: self.roots[from].join(row.path(from)),
            target: self.roots[to].join(row.path(to)),
            kind: kind(meta),
            stamp: stamp(meta),
            replace,
        });
    }

    /// `inside`: the rows of everything in the folder.
    pub(crate) fn delete(&mut self, row: &Row, side: usize, inside: &[Row]) {
        let Some(meta) = &row.sides[side] else {
            return;
        };
        let folder = row.path(side);
        let inside = inside
            .iter()
            .filter_map(|row| {
                let meta = row.sides[side].as_ref()?;
                Some(Inside {
                    path: row.path(side).strip_prefix(folder).ok()?.to_path_buf(),
                    kind: kind(meta),
                    stamp: stamp(meta),
                })
            })
            .collect();
        self.deletes.push(Delete {
            target: self.roots[side].join(folder),
            kind: kind(meta),
            stamp: stamp(meta),
            inside,
        });
    }

    /// What will have been copied, for the comparison after it.
    pub fn copied(&self) -> Copied {
        let mut copied = Copied::default();
        for (to, copies) in self.copies.iter().enumerate() {
            for copy in copies.iter().filter(|copy| copy.kind == NodeKind::File) {
                if let Ok(path) = copy.target.strip_prefix(&self.roots[to]) {
                    let sent = Sent {
                        source: copy.stamp,
                        before: copy.replace,
                    };
                    copied.0.insert((to, path.to_path_buf()), sent);
                }
            }
        }
        copied
    }

    /// Whether something is deleted where there is no Recycle Bin.
    pub fn deletes_for_good(&self) -> bool {
        let mut deletes = self.deletes.iter();
        deletes.any(|delete| device::is_on(&delete.target))
    }

    pub fn roots(&self) -> &[PathBuf; 2] {
        &self.roots
    }

    pub fn is_empty(&self) -> bool {
        self.copies.iter().all(Vec::is_empty) && self.deletes.is_empty()
    }

    /// Whether files are replaced or deleted.
    pub fn is_risky(&self) -> bool {
        self.replaced > 0 || !self.deletes.is_empty()
    }

    /// What to ask before starting.
    pub fn question(&self, separator: &str) -> String {
        let count = |count: usize| {
            let word = if count == 1 { "item" } else { "items" };
            format!("{} {word}", group_digits(count as u64, separator))
        };
        let [left, right] = self.roots.each_ref().map(|root| {
            let who = match device::is_as_root(root) {
                true => " (as root)",
                false => "",
            };
            format!("{}{who}", root.shown())
        });
        let mut text = format!("Synchronize these folders?\n\nLeft: {left}\nRight: {right}\n");
        let totals = &self.totals;
        for (to, name) in [(1, "right"), (0, "left")] {
            if totals.copies[to] > 0 {
                let (items, bytes) = (count(totals.copies[to]), human_bytes(totals.bytes[to]));
                text.push_str(&format!("\nCopy to the {name}: {items}, {bytes}"));
            }
        }
        for (side, name) in [(1, "right"), (0, "left")] {
            if totals.deletes[side] > 0 {
                let items = count(totals.deletes[side]);
                text.push_str(&match device::is_on(&self.roots[side]) {
                    true => format!("\nDelete from the {name}, for good: {items}"),
                    false => format!("\nMove from the {name} to the Recycle Bin: {items}"),
                });
            }
        }
        if self.replaced > 0 {
            text.push_str(&format!(
                "\n\nFiles that are replaced: {}",
                group_digits(self.replaced as u64, separator)
            ));
            if self.newer > 0 {
                let newer = group_digits(self.newer as u64, separator);
                text.push_str(&format!(", {newer} of them by an older one"));
            }
            text.push_str(". They do not go to the Recycle Bin.");
        }
        let left_alone = totals.conflicts + totals.skipped;
        if left_alone > 0 {
            text.push_str(&format!(
                "\n\nLeft as they are: {}, {} of them in conflict.",
                count(left_alone),
                group_digits(totals.conflicts as u64, separator)
            ));
        }
        text
    }

    /// Looks at the folders the items are in, and lists the steps. Reads the
    /// disk, so call it off the UI thread.
    pub fn steps(&self) -> Ready {
        let mut ready = Ready::default();
        for to in [1, 0] {
            let mut folders = Folders::new(&self.roots[to]);
            for copy in &self.copies[to] {
                folders.finish(Some(&copy.target), &mut ready.steps);
                match folders.enter(copy, &mut ready.steps) {
                    Ok(()) => folders.add(copy, &mut ready.steps),
                    Err(why) => ready.left_out.push((copy.source.clone(), why)),
                }
            }
            folders.finish(None, &mut ready.steps);
        }
        let mut folders = self.roots.each_ref().map(|root| Folders::new(root));
        for delete in &self.deletes {
            let side = usize::from(!delete.target.starts_with(&self.roots[0]));
            let parent = delete.target.parent().unwrap_or(&self.roots[side]);
            match folders[side].check(parent) {
                Ok(true) => {
                    let step = Step::Recycle {
                        target: delete.target.clone(),
                        kind: delete.kind,
                        stamp: delete.stamp,
                        inside: delete.inside.clone(),
                    };
                    ready.steps.totals.recycled += step.items();
                    ready.steps.steps.push(step);
                }
                // Gone, and the item with it.
                Ok(false) => {}
                Err(why) => ready.left_out.push((delete.target.clone(), why)),
            }
        }
        ready
    }
}

/// The folders below a root that steps have to do with.
struct Folders<'a> {
    root: &'a Path,
    /// Whether they are there. An error for what is no real folder: a link
    /// that took its place would lead out of the tree.
    known: HashMap<PathBuf, Result<bool, String>>,
    /// Those that steps make.
    made: HashSet<PathBuf>,
    /// Made, and with contents still to come: sources and targets.
    open: Vec<(PathBuf, PathBuf)>,
}

impl<'a> Folders<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            known: HashMap::new(),
            made: HashSet::new(),
            open: Vec::new(),
        }
    }

    /// Whether a folder of the tree is there, with all those above it.
    fn check(&mut self, folder: &Path) -> Result<bool, String> {
        if folder == self.root {
            return Ok(true);
        }
        if let Some(known) = self.known.get(folder) {
            return known.clone();
        }
        let above = match folder.parent() {
            Some(parent) => self.check(parent),
            None => Ok(false),
        };
        let found = match above {
            Ok(true) if device::is_on(folder) => match device::stat(folder) {
                Ok(Some(entry)) if entry.is_dir() && servers::odd(&entry).is_none() => Ok(true),
                Ok(Some(_)) => Err(format!("{} is no longer a folder", folder.shown())),
                Ok(None) => Ok(false),
                Err(error) => Err(error.to_string()),
            },
            Ok(true) => match std::fs::symlink_metadata(folder) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
                Ok(_) => Err(format!("{} is no longer a folder", folder.display())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error.to_string()),
            },
            other => other,
        };
        self.known.insert(folder.to_path_buf(), found.clone());
        found
    }

    fn make(&mut self, source: &Path, target: &Path, out: &mut Steps) {
        out.totals.folders += 1;
        out.steps.push(Step::MakeFolder {
            source: Some(source.to_path_buf()),
            target: target.to_path_buf(),
        });
        self.made.insert(target.to_path_buf());
        self.open.push((source.to_path_buf(), target.to_path_buf()));
    }

    /// Makes the folders a copy needs. Those without a row of their own are
    /// missing here when the comparison was limited to some files.
    fn enter(&mut self, copy: &Copy, out: &mut Steps) -> Result<(), String> {
        let mut missing = Vec::new();
        let mut next = (copy.source.parent(), copy.target.parent());
        while let (Some(source), Some(target)) = next {
            if self.made.contains(target) || self.check(target)? {
                break;
            }
            missing.push((source, target));
            next = (source.parent(), target.parent());
        }
        for (source, target) in missing.into_iter().rev() {
            self.make(source, target, out);
        }
        Ok(())
    }

    fn add(&mut self, copy: &Copy, out: &mut Steps) {
        let (source, target) = (copy.source.clone(), copy.target.clone());
        match copy.kind {
            NodeKind::Folder => self.make(&source, &target, out),
            NodeKind::Link => {
                out.totals.links += 1;
                out.steps.push(Step::CopyLink {
                    source,
                    target,
                    remove_source: false,
                });
            }
            NodeKind::File => {
                out.totals.files += 1;
                out.totals.bytes = out.totals.bytes.saturating_add(copy.stamp.size);
                out.steps.push(Step::CopyFile {
                    source,
                    target,
                    stamp: copy.stamp,
                    replace: copy.replace,
                    remove_source: false,
                });
            }
        }
    }

    /// Finishes the made folders that `next` is not in.
    fn finish(&mut self, next: Option<&Path>, out: &mut Steps) {
        while let Some((_, target)) = self.open.last()
            && !next.is_some_and(|next| next.starts_with(target))
        {
            if let Some((source, target)) = self.open.pop() {
                out.steps.push(Step::FinishFolder { source, target });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::job::tests::{ops, run_with};
    use crate::jobs::job::{Answer, Job, Options, Report, Verify};
    use crate::panel::loader::StdEnumerator;
    use crate::sync::sync_memory::Keeper;
    use crate::sync::tests::{Temp, scan, scan_all, shown};
    use crate::sync::{Mode, Query, Rows, Wish};
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    const SKIP: Answer = Answer::Skip;

    impl Temp {
        fn rows(&self, mode: Mode) -> Rows {
            let (mut rows, summary) = scan(self.query());
            assert_eq!(summary.failed, None);
            rows.set_mode(mode);
            rows
        }

        fn plan(&self, rows: &Rows) -> Plan {
            rows.plan(self.query().roots)
        }

        fn run(&self, plan: &Plan, answers: &[Answer]) -> Report {
            let ready = plan.steps();
            assert_eq!(ready.left_out, []);
            run_with(ready.steps, ops(|_, _| Ok(())), Verify::Contents, answers)
        }

        fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.0.join(name)).ok()
        }

        /// Every item below a side, files with their contents.
        fn tree(&self, side: &str) -> Vec<String> {
            let root = self.0.join(side);
            let (mut found, mut pending) = (Vec::new(), vec![root.clone()]);
            while let Some(dir) = pending.pop() {
                for entry in fs::read_dir(dir).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.strip_prefix(&root).unwrap().display().to_string();
                    if path.is_dir() {
                        found.push(name);
                        pending.push(path);
                    } else {
                        found.push(format!("{name}={}", fs::read_to_string(&path).unwrap()));
                    }
                }
            }
            found.sort();
            found
        }

        fn mixed(name: &str) -> Self {
            let temp = Temp::new(name);
            temp.put("l/same", "a", 0);
            temp.put("r/same", "a", 0);
            temp.put("l/newer", "new", 9);
            temp.put("r/newer", "old", 0);
            temp.put("l/older", "old", 0);
            temp.put("r/older", "newest", 9);
            temp.put("l/mine/deep/file", "1", 0);
            temp.put("r/extra/a", "1", 0);
            temp.put("r/extra/deep/b", "2", 0);
            temp.put("r/gone", "3", 0);
            temp
        }
    }

    /// The index of a shown row.
    fn at(rows: &Rows, name: &str) -> usize {
        let start = format!("{name} ");
        let found = shown(rows).iter().position(|line| line.starts_with(&start));
        found.unwrap_or_else(|| panic!("no {name} in {:?}", shown(rows)))
    }

    fn failed(report: &Report) -> Vec<String> {
        let name = |f: &crate::jobs::job::Failure| {
            let path = f.source.as_ref().unwrap_or(&f.target);
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        report.failed.iter().map(name).collect()
    }

    #[test]
    fn mirroring_makes_the_trees_alike() {
        let temp = Temp::mixed("mirror");
        let rows = temp.rows(Mode::Mirror(1));
        let plan = temp.plan(&rows);
        assert!(plan.is_risky() && !plan.is_empty());
        let text = plan.question(",");
        for part in [
            "Copy to the right: 5 items, 7 B",
            "Move from the right to the Recycle Bin: 5 items",
            "Files that are replaced: 2, 1 of them by an older one",
        ] {
            assert!(text.contains(part), "{text}");
        }
        let steps = plan.steps().steps;
        let recycled: Vec<_> = steps
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Recycle { target, inside, .. } => {
                    Some((target.file_name().unwrap().to_owned(), inside.len()))
                }
                _ => None,
            })
            .collect();
        // The folder in one piece.
        assert_eq!(recycled, [("gone".into(), 0), ("extra".into(), 3)]);
        assert!(matches!(
            steps.steps.last(),
            Some(Step::Recycle { inside, .. }) if inside.len() == 3
        ));
        assert_eq!(steps.totals.items(), 8);
        let report = temp.run(&plan, &[]);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!((report.done.files, report.done.recycled), (3, 5));
        assert_eq!(temp.tree("l"), temp.tree("r"));
        assert!(temp.plan(&temp.rows(Mode::Mirror(1))).is_empty());
    }

    #[test]
    fn updating_deletes_nothing_and_keeps_newer_files() {
        let temp = Temp::mixed("update");
        let left = temp.tree("l");
        let plan = temp.plan(&temp.rows(Mode::Update(1)));
        assert!(!plan.question(",").contains("Recycle Bin: "));
        assert!(temp.run(&plan, &[]).is_clean());
        assert_eq!(temp.tree("l"), left);
        assert_eq!(temp.read("r/older").as_deref(), Some("newest"));
        assert_eq!(temp.read("r/newer").as_deref(), Some("new"));
        assert_eq!(temp.read("r/mine/deep/file").as_deref(), Some("1"));
        assert_eq!(temp.read("r/extra/deep/b").as_deref(), Some("2"));
    }

    #[test]
    fn what_changed_since_the_comparison_stays() {
        let temp = Temp::mixed("changed");
        temp.put("l/fresh", "x", 0);
        let plan = temp.plan(&temp.rows(Mode::Mirror(1)));
        temp.put("l/newer", "newest", 20);
        temp.put("r/older", "mine", 30);
        temp.put("r/fresh", "theirs", 0);
        temp.put("r/gone", "3!", 0);
        temp.put("r/extra/deep/late", "4", 0);
        let report = temp.run(&plan, &[SKIP; 5]);
        assert_eq!(
            failed(&report),
            ["fresh", "newer", "older", "gone", "extra"]
        );
        assert!(report.details().contains("late"), "{}", report.details());
        assert_eq!(temp.read("r/newer").as_deref(), Some("old"));
        assert_eq!(temp.read("r/older").as_deref(), Some("mine"));
        assert_eq!(temp.read("r/fresh").as_deref(), Some("theirs"));
        assert_eq!(temp.read("r/gone").as_deref(), Some("3!"));
        assert_eq!(temp.read("r/extra/a").as_deref(), Some("1"));
        // The rest was done.
        assert_eq!(temp.read("r/mine/deep/file").as_deref(), Some("1"));
    }

    #[test]
    fn a_deletion_needs_the_same_date_and_does_not_mind_what_is_gone() {
        let temp = Temp::mixed("dates");
        let plan = temp.plan(&temp.rows(Mode::Mirror(1)));
        temp.put("r/extra/deep/b", "9", 5);
        fs::remove_file(temp.0.join("r/gone")).unwrap();
        fs::remove_file(temp.0.join("r/extra/a")).unwrap();
        let report = temp.run(&plan, &[SKIP]);
        assert_eq!(failed(&report), ["extra"]);
        assert_eq!(temp.read("r/extra/deep/b").as_deref(), Some("9"));
    }

    #[test]
    fn folders_follow_what_is_chosen_in_them() {
        let temp = Temp::mixed("choices");
        let mut rows = temp.rows(Mode::Mirror(1));
        let proposed = shown(&rows);
        let [deep, extra] = ["extra/deep/b", "extra"].map(|name| at(&rows, name));
        assert_eq!(rows.choose(&[deep], Wish::Skip), 0);
        let lines = shown(&rows);
        for line in ["extra -", "extra/a >x", "extra/deep -", "extra/deep/b -"] {
            assert!(lines.contains(&line.to_owned()), "{line}: {lines:?}");
        }
        assert_eq!((rows.totals().deletes, rows.totals().skipped), ([0, 2], 3));
        assert_eq!(rows.choose(&[deep], Wish::Proposed), 0);
        assert_eq!(shown(&rows), proposed);
        // One file to the left takes its folders along.
        rows.choose(&[extra], Wish::Skip);
        rows.choose(&[deep], Wish::Copy(0));
        let lines = shown(&rows);
        for line in ["extra <", "extra/a -", "extra/deep <", "extra/deep/b <"] {
            assert!(lines.contains(&line.to_owned()), "{line}: {lines:?}");
        }
        assert!(temp.run(&temp.plan(&rows), &[]).is_clean());
        assert_eq!(temp.read("l/extra/deep/b").as_deref(), Some("2"));
        assert_eq!(temp.read("l/extra/a"), None);
        assert_eq!(temp.read("r/extra/a").as_deref(), Some("1"));
    }

    #[test]
    fn part_of_a_folder_can_be_deleted() {
        let temp = Temp::mixed("part");
        let mut rows = temp.rows(Mode::Mirror(1));
        let keep = at(&rows, "extra/a");
        rows.choose(&[keep], Wish::Skip);
        assert!(temp.run(&temp.plan(&rows), &[]).is_clean());
        assert_eq!(temp.read("r/extra/a").as_deref(), Some("1"));
        assert!(!temp.0.join("r/extra/deep").exists());
    }

    #[test]
    fn wishes_that_make_no_sense_are_refused() {
        let temp = Temp::mixed("refused");
        temp.put("l/kind", "1", 0);
        temp.put("r/kind/file", "1", 0);
        let mut rows = temp.rows(Mode::Mirror(1));
        let before = shown(&rows);
        for (name, wish) in [
            ("kind", Wish::Copy(1)),
            ("kind", Wish::Delete),
            ("same", Wish::Skip),
            ("newer", Wish::Delete),
            ("gone", Wish::Copy(1)),
        ] {
            let index = at(&rows, name);
            assert_eq!(rows.choose(&[index], wish), 1, "{name} {wish:?}");
        }
        assert_eq!(shown(&rows), before);
        let plan = temp.plan(&rows);
        assert!(plan.question(",").contains("1 item, 1 of them in conflict"));
        temp.run(&plan, &[]);
        assert_eq!(temp.read("r/kind/file").as_deref(), Some("1"));
    }

    #[test]
    fn a_folder_with_items_left_out_is_not_deleted() {
        let temp = Temp::mixed("left-out");
        temp.put("r/extra/deep/c.tmp", "t", 0);
        let mut query = temp.query();
        query.mask = crate::panel::mask::Mask::parse("*|*.tmp");
        let (mut rows, _) = scan(query.clone());
        rows.set_mode(Mode::Mirror(1));
        let extra = at(&rows, "extra");
        // Its files may be deleted, but not the folder.
        assert_eq!(rows.choose(&[extra], Wish::Delete), 1);
        assert!(temp.run(&rows.plan(query.roots), &[]).is_clean());
        assert_eq!(
            temp.tree("r")
                .iter()
                .filter(|n| n.contains("extra"))
                .count(),
            3
        );
        assert_eq!(temp.read("r/extra/deep/c.tmp").as_deref(), Some("t"));
    }

    #[test]
    fn folders_without_a_row_are_made_when_needed() {
        let temp = Temp::mixed("limited");
        temp.put("l/mine/deep/x.txt", "x", 0);
        temp.put("l/mine/y.txt", "y", 0);
        let mut query = temp.query();
        query.mask = crate::panel::mask::Mask::parse("*.txt");
        let (mut rows, _) = scan(query.clone());
        rows.set_mode(Mode::Mirror(1));
        let plan = rows.plan(query.roots);
        assert_eq!(plan.steps().steps.totals.folders, 2);
        assert!(temp.run(&plan, &[]).is_clean());
        assert_eq!(temp.read("r/mine/deep/x.txt").as_deref(), Some("x"));
        assert_eq!(temp.read("r/mine/y.txt").as_deref(), Some("y"));
        assert_eq!(temp.read("r/mine/deep/file"), None);
    }

    #[test]
    fn nothing_goes_through_a_folder_that_was_replaced() {
        let temp = Temp::new("replaced");
        temp.put("l/sub/a", "1", 0);
        temp.put("r/sub/b", "2", 0);
        let plan = temp.plan(&temp.rows(Mode::Mirror(1)));
        fs::remove_dir_all(temp.0.join("r/sub")).unwrap();
        temp.put("r/sub", "a file now", 0);
        let ready = plan.steps();
        assert_eq!(ready.steps.steps, []);
        assert_eq!(ready.left_out.len(), 2);
        assert!(ready.left_out[0].1.contains("no longer a folder"));
    }

    #[test]
    fn stopped_midway_the_rest_can_be_done_later() {
        let temp = Temp::mixed("stopped");
        let steps = temp.plan(&temp.rows(Mode::Mirror(1))).steps().steps;
        let count = steps.steps.len();
        let ops = ops(|what, path| {
            if what == "halfway" && path.ends_with("older") {
                std::thread::sleep(Duration::from_millis(100));
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
        let job = Job::start(
            steps,
            Arc::new(ops),
            Options::default(),
            None,
            Arc::new(|| {}),
        )
        .unwrap();
        while !job.progress().current.ends_with("older") {
            std::thread::sleep(Duration::from_millis(1));
        }
        job.cancel();
        let report = loop {
            if let Some(report) = job.report() {
                break report;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(report.cancelled && report.not_run > 0 && report.not_run < count);
        assert_eq!(report.done.recycled, 0);
        // The file it was at is whole, and nothing unfinished is left.
        assert_eq!(temp.read("r/older").as_deref(), Some("newest"));
        assert!(!temp.tree("r").iter().any(|name| name.contains("~fn")));
        let rest = temp.rows(Mode::Mirror(1));
        assert!(shown(&rest).contains(&"newer =".to_owned()));
        assert!(temp.run(&temp.plan(&rest), &[]).is_clean());
        assert_eq!(temp.tree("l"), temp.tree("r"));
    }

    // ----- Two-way, with what is remembered ---------------------------------

    fn keeper(temp: &Temp) -> Keeper {
        Keeper {
            dir: temp.0.join("memory"),
            identify: Arc::new(|path| path.display().to_string()),
        }
    }

    fn compare(temp: &Temp, query: &Query) -> Rows {
        let (enumerator, sensitive) = (Arc::new(StdEnumerator), Arc::new(|_: &Path| false));
        let (mut rows, summary) =
            scan_all(query.clone(), enumerator, sensitive, Some(keeper(temp)));
        assert_eq!(summary.failed, None);
        rows.show(crate::sync::tests::DIFFERENCES);
        rows
    }

    /// Compares, and remembers as the window does.
    fn look(temp: &Temp, query: &Query, ran: bool) -> Rows {
        let rows = compare(temp, query);
        if let Some(memory) = rows.memory(query, ran) {
            memory.save().unwrap();
        }
        rows
    }

    fn both_ways(temp: &Temp) {
        let rows = look(temp, &temp.query(), false);
        assert!(temp.run(&temp.plan(&rows), &[]).is_clean());
        look(temp, &temp.query(), true);
    }

    /// Two trees that were synchronized.
    fn synced(name: &str) -> Temp {
        let temp = Temp::new(name);
        for item in [
            "l/a",
            "l/b",
            "r/c",
            "r/d",
            "l/dir/x",
            "l/dir/deep/y",
            "r/dir/z",
        ] {
            temp.put(item, item, 0);
        }
        both_ways(&temp);
        assert_eq!(temp.tree("l"), temp.tree("r"));
        assert!(compare(&temp, &temp.query()).is_known());
        temp
    }

    fn remove(temp: &Temp, name: &str) {
        let path = temp.0.join(name);
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn both_ways_pass_on_what_changed_since_the_last_time() {
        let temp = synced("two-way");
        temp.put("l/a", "newer", 9);
        // An older date is a change too.
        fs::write(temp.0.join("r/b"), "back").unwrap();
        temp.put("r/b", "back", 0);
        remove(&temp, "l/c");
        remove(&temp, "r/dir");
        temp.put("l/new", "n", 0);
        let rows = look(&temp, &temp.query(), false);
        assert_eq!(
            shown(&rows),
            [
                "a >",
                "b <",
                "c >x",
                "new >",
                "dir x<",
                "dir/x x<",
                "dir/z x<",
                "dir/deep x<",
                "dir/deep/y x<",
            ]
        );
        both_ways(&temp);
        assert_eq!(temp.tree("l"), ["a=newer", "b=back", "d=r/d", "new=n"]);
        assert_eq!(temp.tree("l"), temp.tree("r"));
    }

    #[test]
    fn what_changed_on_both_sides_is_a_conflict_until_the_user_decides() {
        let temp = synced("conflicts");
        temp.put("l/a", "left!", 9);
        temp.put("r/a", "right", 20);
        remove(&temp, "l/b");
        temp.put("r/b", "edited", 9);
        temp.put("l/both", "1", 0);
        temp.put("r/both", "2!", 9);
        for _ in 0..2 {
            let rows = look(&temp, &temp.query(), true);
            assert_eq!(shown(&rows), ["a !", "b !", "both !"]);
            assert_eq!(rows.get(0).unwrap().0.reason(), "Changed on both sides");
            assert_eq!(
                rows.get(1).unwrap().0.reason(),
                "Deleted on the left, changed on the right"
            );
            assert!(temp.plan(&rows).is_empty());
        }
        let mut rows = look(&temp, &temp.query(), false);
        assert_eq!(rows.choose(&[0], Wish::Copy(1)), 0);
        assert_eq!(rows.choose(&[1, 2], Wish::Copy(0)), 0);
        assert!(temp.run(&temp.plan(&rows), &[]).is_clean());
        assert_eq!(shown(&look(&temp, &temp.query(), true)), [""; 0]);
        assert_eq!(temp.read("r/a").as_deref(), Some("left!"));
        assert_eq!(temp.read("l/b").as_deref(), Some("edited"));
        // Decided means known again.
        temp.put("l/a", "later", 30);
        assert_eq!(shown(&look(&temp, &temp.query(), false)), ["a >"]);
    }

    #[test]
    fn a_deleted_folder_stays_for_what_is_new_or_changed_in_it() {
        let temp = synced("folder");
        remove(&temp, "l/dir");
        temp.put("r/dir/deep/new", "n", 0);
        let rows = look(&temp, &temp.query(), false);
        assert_eq!(
            shown(&rows),
            [
                "dir <",
                "dir/x >x",
                "dir/z >x",
                "dir/deep <",
                "dir/deep/new <",
                "dir/deep/y >x",
            ]
        );
        both_ways(&temp);
        assert_eq!(temp.tree("l"), temp.tree("r"));
        assert_eq!(temp.read("l/dir/deep/new").as_deref(), Some("n"));

        remove(&temp, "l/dir");
        temp.put("r/dir/deep/new", "changed", 9);
        let rows = look(&temp, &temp.query(), false);
        assert_eq!(shown(&rows), ["dir -", "dir/deep -", "dir/deep/new !"]);
    }

    #[test]
    fn a_side_that_is_empty_now_deletes_nothing() {
        let temp = synced("emptied");
        remove(&temp, "l");
        fs::create_dir(temp.0.join("l")).unwrap();
        let rows = look(&temp, &temp.query(), false);
        assert!(shown(&rows).iter().all(|line| line.ends_with('!')));
        assert!(temp.plan(&rows).is_empty());
    }

    #[test]
    fn a_comparison_of_some_files_forgets_nothing_about_the_others() {
        let temp = synced("partly");
        temp.put("l/note.txt", "1", 0);
        let mut query = temp.query();
        query.mask = crate::panel::mask::Mask::parse("*.txt");
        let rows = look(&temp, &query, false);
        assert!(temp.run(&rows.plan(query.roots.clone()), &[]).is_clean());
        look(&temp, &query, true);
        query = temp.query();
        query.subfolders = false;
        look(&temp, &query, false);
        for gone in ["l/a", "l/note.txt", "l/dir"] {
            remove(&temp, gone);
        }
        let rows = look(&temp, &temp.query(), false);
        let lines = shown(&rows);
        assert_eq!(lines.len(), 7, "{lines:?}");
        assert!(lines.iter().all(|line| line.ends_with(" >x")), "{lines:?}");
    }

    #[test]
    fn what_is_gone_on_both_sides_is_forgotten() {
        let temp = synced("gone");
        remove(&temp, "l/a");
        remove(&temp, "r/a");
        look(&temp, &temp.query(), false);
        // Put back from somewhere, with its old date.
        temp.put("r/a", "l/a", 0);
        assert_eq!(shown(&look(&temp, &temp.query(), false)), ["a <"]);
    }

    #[test]
    fn only_a_synchronization_makes_differing_folders_known() {
        let temp = Temp::mixed("first");
        for _ in 0..2 {
            let rows = look(&temp, &temp.query(), false);
            assert!(!rows.is_known());
            assert_eq!(rows.totals().deletes, [0, 0]);
            assert_eq!(rows.totals().conflicts, 0);
        }
        // The other modes go by the folders alone.
        both_ways(&temp);
        remove(&temp, "l/gone");
        let mut rows = look(&temp, &temp.query(), false);
        assert_eq!(shown(&rows), ["gone >x"]);
        rows.set_mode(Mode::Update(0));
        assert_eq!(shown(&rows), ["gone <"]);
    }
}
