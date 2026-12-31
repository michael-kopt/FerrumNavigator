//! A record of each running job on disk, so that work cut short by a crash
//! can be explained afterwards. It is never used to continue or repeat a
//! job: the user is told what state things are in, and decides.
//!
//! One text file per job, `<tag>.job`: a header, then a line when a step
//! begins (`>`), and one when it was done (`+`) or left undone (`-`), each
//! with the number of the step, as several can be under way. Lines
//! go to the system as they are written, so they survive a crash of the
//! program; only the header is also flushed to the disk, so after a power
//! failure the last lines may be missing.
//!
//! The job holds a lock on its file. A record that can be locked belongs to
//! a program that is gone.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::jobs::job::FileOps;
use crate::jobs::plan::{Operation, Step};
use crate::jobs::rename_job::{Known, Renamed};
use crate::remote::device::Shown;

const FORMAT: &str = "ferrum-job 1";
/// Staged copies are named `~fn-<tag>-<step>.tmp`.
const STAGED_START: &str = "~fn-";
const STAGED_END: &str = ".tmp";

/// What a job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Copy,
    Move,
    /// Writes a new archive, which then takes the place of the old one.
    Pack,
    /// Makes two folder trees alike; steps may go either way.
    Sync,
    /// Multi-rename; its temporary names hold the items themselves.
    Rename,
}

impl From<Operation> for Task {
    fn from(operation: Operation) -> Self {
        match operation {
            Operation::Copy => Task::Copy,
            Operation::Move => Task::Move,
        }
    }
}

/// What a job writes down about itself, and where.
#[derive(Debug, Clone)]
pub struct Record {
    /// The folder for the records; made when missing.
    pub dir: PathBuf,
    pub task: Task,
    pub from: PathBuf,
    pub to: PathBuf,
}

/// The temporary name for step `index` of job `tag`.
pub fn staged_name(tag: &str, index: usize) -> String {
    format!("{STAGED_START}{tag}-{index:x}{STAGED_END}")
}

/// The open record of a running job.
#[derive(Debug)]
pub struct Journal {
    file: File,
    path: PathBuf,
}

impl Journal {
    pub fn create(record: &Record, tag: &str, steps: usize) -> io::Result<Journal> {
        fs::create_dir_all(&record.dir)?;
        let path = record.dir.join(format!("{tag}.job"));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.try_lock()?;
        let operation = match record.task {
            Task::Copy => "copy",
            Task::Move => "move",
            Task::Pack => "pack",
            Task::Sync => "sync",
            Task::Rename => "rename",
        };
        let started = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        write!(
            file,
            "{FORMAT}\noperation {operation}\nstarted {started}\nsteps {steps}\nfrom {}\nto {}\n\n",
            record.from.display(),
            record.to.display()
        )?;
        file.sync_all()?;
        Ok(Journal { file, path })
    }

    pub fn begin(&mut self, index: usize, step: &Step) -> io::Result<()> {
        let (kind, source, target) = match step {
            Step::MakeFolder { target, .. } => ("make", None, target),
            Step::CopyFile { source, target, .. } => ("copy", Some(source), target),
            Step::CopyLink { source, target, .. } => ("link", Some(source), target),
            Step::Rename { source, target, .. } => ("rename", Some(source), target),
            Step::FinishFolder { source, target } => ("finish", Some(source), target),
            Step::RemoveFolder { source } => ("remove", None, source),
            Step::Recycle { target, .. } => ("recycle", None, target),
        };
        let source = source.map(|s| s.display().to_string()).unwrap_or_default();
        // One write per line, so that a crash cannot leave half of one.
        self.line(&format!(
            "> {index:x}\t{kind}\t{source}\t{}\n",
            target.display()
        ))
    }

    /// The one step of packing.
    pub fn begin_archive(&mut self, archive: &Path) -> io::Result<()> {
        self.line(&format!("> 0\tpack\t\t{}\n", archive.display()))
    }

    /// A step of a multi-rename, with what tells the item from others.
    pub fn begin_rename(
        &mut self,
        index: usize,
        from: &Path,
        to: &Path,
        known: Option<Known>,
    ) -> io::Result<()> {
        self.line(&format!(
            "> {index:x}\trename\t{}\t{}\t{}\n",
            from.display(),
            to.display(),
            known.map(Known::to_text).unwrap_or_default()
        ))
    }

    pub fn end(&mut self, index: usize, done: bool) -> io::Result<()> {
        self.line(&format!("{} {index:x}\n", if done { '+' } else { '-' }))
    }

    fn line(&mut self, text: &str) -> io::Result<()> {
        self.file.write_all(text.as_bytes())
    }

    /// The job ended by itself: nothing to explain later.
    pub fn close(self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The step a job was in when it was cut short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    pub kind: String,
    /// Empty for making and removing a folder.
    pub source: PathBuf,
    pub target: PathBuf,
    known: Option<Known>,
}

/// A job that did not end by itself. Holds the lock on its record, so no
/// other window reports it too.
#[derive(Debug)]
pub struct Interrupted {
    path: PathBuf,
    /// Keeps the lock.
    _file: File,
    /// `None` when the record is damaged.
    pub header: Option<Header>,
    pub done: usize,
    pub undone: usize,
    /// Several, when it copied several files at a time.
    pub current: Vec<Current>,
    /// Unfinished copies of this job that are still there.
    pub temporary: Vec<PathBuf>,
    /// The finished steps of a multi-rename.
    renames: Vec<Current>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub task: Task,
    pub started: SystemTime,
    pub steps: usize,
    pub from: PathBuf,
    pub to: PathBuf,
}

/// The records in `dir` whose program is gone. Reads the disk where the
/// jobs worked, so call it off the UI thread.
pub fn interrupted(dir: &Path) -> Vec<Interrupted> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Interrupted> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "job"))
        .filter_map(|path| read(path).ok())
        .collect();
    found.sort_by_key(|i| i.header.as_ref().map(|h| h.started));
    found
}

fn read(path: PathBuf) -> io::Result<Interrupted> {
    let mut file = OpenOptions::new().read(true).write(true).open(&path)?;
    file.try_lock()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    let header = parse_header(&mut lines);
    let (mut done, mut undone, mut last) = (0, 0, None);
    let mut open: Vec<(&str, Current)> = Vec::new();
    let mut renames = Vec::new();
    for line in lines {
        match line.split_at_checked(1) {
            Some((sign @ ("+" | "-"), index)) => {
                // Records of older versions have no number here.
                let is_it = |(step, _): &(&str, Current)| *step == index.trim();
                let at = open.iter().position(is_it).or(open.len().checked_sub(1));
                let step = at.map(|at| open.remove(at).1);
                if sign == "+" {
                    done += 1;
                    renames.extend(step.filter(|step| step.kind == "rename"));
                } else {
                    undone += 1;
                }
            }
            Some((">", rest)) => {
                let fields: Vec<&str> = rest.split('\t').collect();
                if let [index, kind, source, target, ref more @ ..] = fields[..] {
                    let step = Current {
                        kind: kind.to_owned(),
                        source: source.into(),
                        target: target.into(),
                        known: more.first().and_then(|text| Known::parse(text)),
                    };
                    last = step.target.parent().map(Path::to_path_buf);
                    open.push((index.trim(), step));
                }
            }
            _ => {}
        }
    }
    // Temporary files are looked for by the job's name rather than taken
    // from the record: its last lines can be missing.
    let mut temporary = Vec::new();
    if let (Some(tag), Some(header)) = (path.file_stem().and_then(|s| s.to_str()), &header)
        && header.task != Task::Rename
    {
        let mut folders = vec![header.to.clone()];
        let places = open.iter().filter_map(|(_, step)| step.target.parent());
        for folder in places.map(Path::to_path_buf).chain(last) {
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        for folder in folders {
            if crate::remote::device::is_on(&folder) {
                continue;
            }
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                if is_staged(&entry.file_name().to_string_lossy(), tag)
                    && (header.task == Task::Pack || entry.file_type().is_ok_and(|t| t.is_file()))
                {
                    temporary.push(entry.path());
                }
            }
        }
    }
    Ok(Interrupted {
        path,
        _file: file,
        header,
        done,
        undone,
        current: open.into_iter().map(|(_, step)| step).collect(),
        temporary,
        renames,
    })
}

fn parse_header<'a>(lines: &mut impl Iterator<Item = &'a str>) -> Option<Header> {
    if lines.next()? != FORMAT {
        return None;
    }
    let mut field = |name: &str| {
        let line = lines.next()?;
        line.strip_prefix(name)?.strip_prefix(' ')
    };
    let task = match field("operation")? {
        "copy" => Task::Copy,
        "move" => Task::Move,
        "pack" => Task::Pack,
        "sync" => Task::Sync,
        "rename" => Task::Rename,
        _ => return None,
    };
    let started = field("started")?.parse().ok()?;
    let steps = field("steps")?.parse().ok()?;
    Some(Header {
        task,
        started: UNIX_EPOCH.checked_add(Duration::from_secs(started))?,
        steps,
        from: field("from")?.into(),
        to: field("to")?.into(),
    })
}

/// Whether `name` is exactly a temporary name of job `tag`.
fn is_staged(name: &str, tag: &str) -> bool {
    name.strip_prefix(STAGED_START)
        .and_then(|rest| rest.strip_prefix(tag))
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(STAGED_END))
        .is_some_and(|step| !step.is_empty() && step.chars().all(|c| c.is_ascii_hexdigit()))
}

impl Interrupted {
    /// What is known, as sentences. `renamed` comes from
    /// [`Interrupted::renamed`]; `when` formats the start time.
    pub fn text(&self, renamed: &[Renamed], when: impl Fn(SystemTime) -> String) -> String {
        let Some(header) = &self.header else {
            return format!(
                "A copy or move was interrupted, but its record is damaged:\n{}",
                self.path.shown()
            );
        };
        let what = match header.task {
            Task::Copy => "Copying",
            Task::Move => "Moving",
            Task::Sync => "Synchronizing",
            Task::Pack => {
                return format!(
                    "Packing was interrupted.\n\nFrom: {}\nTo an archive in: {}\nStarted: {}\n\n\
                     An archive that was there before is unharmed: a new one takes its place only \
                     when it is complete. Nothing will be continued by itself.",
                    header.from.shown(),
                    header.to.shown(),
                    when(header.started)
                );
            }
            Task::Rename => {
                let open = self.current.iter().find(|c| c.kind == "rename");
                return Self::rename_text(renamed, open, header, &when);
            }
        };
        let (from, to) = match header.task {
            Task::Sync => ("Left", "Right"),
            _ => ("From", "To"),
        };
        let mut text = format!(
            "{what} was interrupted.\n\n{from}: {}\n{to}: {}\nStarted: {}\nSteps done: {} of {}",
            header.from.shown(),
            header.to.shown(),
            when(header.started),
            self.done,
            header.steps
        );
        if self.undone > 0 {
            text.push_str(&format!(" ({} failed or were skipped)", self.undone));
        }
        for current in &self.current {
            text.push_str("\n\n");
            text.push_str(&self.describe(current));
        }
        if header.task == Task::Move && self.done > 0 {
            text.push_str(
                "\n\nThe files moved last may be at both places. Keep the original then, unless \
                 you have checked the other one.",
            );
        }
        text.push_str("\n\nWhat was finished stays. Nothing will be continued by itself.");
        text
    }

    fn rename_text(
        renamed: &[Renamed],
        open: Option<&Current>,
        header: &Header,
        when: &dyn Fn(SystemTime) -> String,
    ) -> String {
        let on_server = crate::remote::device::is_on(&header.from);
        // There is no other way back than by hand.
        let most = if on_server { 20 } else { 5 };
        let name = |path: &Path| {
            let name = path.file_name().unwrap_or_default().display().to_string();
            crate::remote::servers::readable(&name)
        };
        let mut text = format!(
            "Renaming was interrupted.\n\nFolder: {}\nStarted: {}\nItems with a new name now: {}",
            header.from.shown(),
            when(header.started),
            renamed.len()
        );
        for one in renamed.iter().take(most) {
            text.push_str(&format!(
                "\n    {} is now {}",
                name(&one.from),
                name(&one.to)
            ));
        }
        if renamed.len() > most {
            text.push_str(&format!("\n    and {} more", renamed.len() - most));
        }
        if let Some(open) = open.filter(|_| on_server) {
            text.push_str(&format!(
                "\n\nThis one has its old name or the new one:\n    {} or {}",
                name(&open.source),
                name(&open.target)
            ));
        }
        text.push_str("\n\nNothing will be continued by itself.");
        text
    }

    /// For a multi-rename: the items that have another name now than at the
    /// start, going by the record and by what is on the disk.
    pub fn renamed(&self, ops: &dyn FileOps) -> Vec<Renamed> {
        // A server is not connected now; what was finished there is known from
        // the record alone.
        let there =
            |path: &Path| !crate::remote::device::is_on(path) && fs::symlink_metadata(path).is_ok();
        let cut_short = self
            .current
            .iter()
            .filter(|c| c.kind == "rename" && !there(&c.source) && there(&c.target));
        let mut now: Vec<Renamed> = Vec::new();
        for step in self.renames.iter().chain(cut_short) {
            match now.iter_mut().find(|r| r.to == step.source) {
                Some(earlier) => earlier.to.clone_from(&step.target),
                None => now.push(Renamed {
                    from: step.source.clone(),
                    to: step.target.clone(),
                    known: step.known,
                }),
            }
        }
        now.retain(|r| {
            r.from != r.to
                && (crate::remote::device::is_on(&r.to)
                    || match (r.known, Known::read(ops, &r.to)) {
                        (Some(then), Ok(Some(now))) => then.is_still(&now),
                        _ => there(&r.to),
                    })
        });
        now
    }

    /// Where the step that was cut short stands, going by the disk now.
    fn describe(&self, current: &Current) -> String {
        // What is not on this computer cannot be asked now, and stays until
        // its copy is complete.
        let there =
            |path: &Path| crate::remote::device::is_on(path) || fs::symlink_metadata(path).is_ok();
        let (source, target) = (&current.source, &current.target);
        match current.kind.as_str() {
            "copy" if !self.temporary.is_empty() && there(source) => format!(
                "This file was being copied. The original is still there:\n{}",
                source.shown()
            ),
            // Without a connection nobody can say more.
            "copy" if crate::remote::device::abilities(target).far => format!(
                "This file was being copied:\n{}\nto {}\nLook there whether it has arrived. A part of \
                 it may be left beside it, with a name that starts with \"{STAGED_START}\".",
                source.shown(),
                target.shown()
            ),
            "copy" | "link" | "rename" => {
                let state = match (there(source), there(target)) {
                    (true, true) => {
                        "Both the original and the destination are there. Compare them before \
                         removing either"
                    }
                    (true, false) => "It is still at its old place only",
                    (false, true) => "It has arrived at the destination",
                    (false, false) => "It cannot be found now at either place",
                };
                format!(
                    "The last item was:\n{}\nto {}\n{state}.",
                    source.shown(),
                    target.shown()
                )
            }
            "recycle" if crate::remote::device::is_on(target) => format!(
                "This was being deleted there. Look what is left of it:\n{}",
                target.shown()
            ),
            "recycle" => format!(
                "This was being moved to the Recycle Bin, and is {}:\n{}",
                if there(target) {
                    "still there"
                } else {
                    "gone now"
                },
                target.shown()
            ),
            _ => format!("The last folder was:\n{}", target.shown()),
        }
    }

    /// The user has been told: deletes the record and, when asked to, the
    /// temporary files. Returns those that could not be deleted.
    pub fn dismiss(self, delete_temporary: bool) -> Vec<(PathBuf, io::Error)> {
        let mut failed = Vec::new();
        if delete_temporary {
            for path in &self.temporary {
                if let Err(error) = remove(path) {
                    failed.push((path.clone(), error));
                }
            }
        }
        let _ = fs::remove_file(&self.path);
        failed
    }
}

/// Also removes a read-only file: the copy already has its attributes.
fn remove(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        // Where WinRAR worked: only files of its own are in it.
        return fs::remove_dir_all(path);
    }
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        #[expect(clippy::permissions_set_readonly_false, reason = "deleted next")]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::plan::Stamp;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = crate::testing::temp_root()
                .join(format!("ferrum-journal-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for sub in ["src", "dst"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Self(dir)
        }

        fn record(&self) -> Record {
            Record {
                dir: self.0.join("jobs"),
                task: Task::Move,
                from: self.0.join("src"),
                to: self.0.join("dst"),
            }
        }

        fn copy(&self, name: &str) -> Step {
            Step::CopyFile {
                source: self.0.join("src").join(name),
                target: self.0.join("dst").join(name),
                stamp: Stamp {
                    size: 1,
                    modified: None,
                },
                replace: None,
                remove_source: true,
            }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn when(_: SystemTime) -> String {
        "today".to_owned()
    }

    #[test]
    fn a_synchronization_cut_short_names_both_sides_and_the_deletion() {
        let t = Temp::new("sync");
        let record = Record {
            task: Task::Sync,
            ..t.record()
        };
        let target = t.0.join("dst").join("gone");
        let mut journal = Journal::create(&record, "cd-1", 2).unwrap();
        let step = Step::Recycle {
            target: target.clone(),
            kind: crate::jobs::plan::NodeKind::File,
            stamp: Stamp {
                size: 1,
                modified: None,
            },
            inside: Vec::new(),
        };
        journal.begin(0, &step).unwrap();
        drop(journal);
        let found = interrupted(&record.dir);
        assert_eq!(found[0].header.as_ref().unwrap().task, Task::Sync);
        let text = found[0].text(&[], when);
        for part in [
            "Synchronizing was interrupted",
            "Left: ",
            "Right: ",
            "Recycle Bin, and is gone now",
            &target.display().to_string(),
        ] {
            assert!(text.contains(part), "{text}");
        }
    }

    #[test]
    fn the_folder_winrar_worked_in_goes_as_well() {
        let t = Temp::new("winrar");
        let mut record = t.record();
        let ours = t.0.join("dst").join(staged_name("ab-1", 1));
        let other = t.0.join("dst").join(staged_name("ab-2", 1));
        for folder in [&ours, &other] {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("__rar_0.123"), "half").unwrap();
        }
        // Only packing makes one.
        drop(Journal::create(&record, "ab-1", 1).unwrap());
        assert!(interrupted(&record.dir)[0].temporary.is_empty());
        fs::remove_file(record.dir.join("ab-1.job")).unwrap();
        record.task = Task::Pack;
        drop(Journal::create(&record, "ab-1", 1).unwrap());
        let job = interrupted(&record.dir).remove(0);
        assert_eq!(job.temporary, std::slice::from_ref(&ours));
        assert!(job.dismiss(true).is_empty());
        assert!(!ours.exists() && other.exists());
    }

    #[test]
    fn a_job_cut_short_is_explained_and_only_its_own_files_go() {
        let t = Temp::new("cut");
        let record = t.record();
        let mut journal = Journal::create(&record, "ab-1", 3).unwrap();
        fs::write(t.0.join("src").join("b"), "b").unwrap();
        journal.begin(0, &t.copy("a")).unwrap();
        journal.end(0, true).unwrap();
        journal.begin(1, &t.copy("b")).unwrap();
        let ours = t.0.join("dst").join(staged_name("ab-1", 1));
        let others = ["~fn-ab-12-1.tmp", "~fn-ab-1-zz.tmp", "~fn-ab-1-1.tmp.txt"];
        fs::write(&ours, "half").unwrap();
        let mut permissions = fs::metadata(&ours).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&ours, permissions).unwrap();
        for name in others {
            fs::write(t.0.join("dst").join(name), "not ours").unwrap();
        }

        assert!(interrupted(&record.dir).is_empty(), "still running");
        drop(journal); // as when the process dies
        let mut found = interrupted(&record.dir);
        assert_eq!(found.len(), 1);
        assert!(interrupted(&record.dir).is_empty(), "reported once");
        let job = found.remove(0);
        assert_eq!((job.done, job.undone), (1, 0));
        assert_eq!(job.temporary, std::slice::from_ref(&ours));
        let text = job.text(&[], when);
        for part in ["Moving was", "today", "1 of 3", "original is still there"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(job.dismiss(true).is_empty());
        assert!(!ours.exists());
        for name in others {
            assert!(t.0.join("dst").join(name).exists(), "{name}");
        }
        assert!(interrupted(&record.dir).is_empty());
        assert!(t.0.join("src").join("b").exists());
    }

    #[test]
    fn several_files_can_be_open() {
        let t = Temp::new("several");
        let record = t.record();
        let mut journal = Journal::create(&record, "ab-1", 9).unwrap();
        for (index, name) in ["a", "b", "c", "d"].into_iter().enumerate() {
            fs::write(t.0.join("src").join(name), name).unwrap();
            journal.begin(index, &t.copy(name)).unwrap();
        }
        journal.end(2, true).unwrap();
        journal.end(0, false).unwrap();
        drop(journal);
        let job = interrupted(&record.dir).remove(0);
        assert_eq!((job.done, job.undone), (1, 1));
        let names: Vec<_> = job.current.iter().map(|c| c.target.file_name()).collect();
        assert_eq!(names, [Some("b".as_ref()), Some("d".as_ref())]);
        let text = job.text(&[], when);
        assert!(!text.contains(&t.0.join("src").join("c").display().to_string()));
        // As written by earlier versions.
        let mut journal = Journal::create(&record, "ab-2", 9).unwrap();
        journal.begin(0, &t.copy("a")).unwrap();
        journal.line("+\n").unwrap();
        journal.begin(1, &t.copy("b")).unwrap();
        drop(journal);
        drop(job);
        let jobs = interrupted(&record.dir);
        let old = jobs.iter().find(|j| j.undone == 0).unwrap();
        assert_eq!((old.done, old.current.len()), (1, 1));
    }

    #[test]
    fn the_last_step_is_judged_by_the_disk() {
        let t = Temp::new("state");
        let record = t.record();
        let (source, target) = (t.0.join("src").join("a"), t.0.join("dst").join("a"));
        let text = |tag: &str| {
            let mut journal = Journal::create(&record, tag, 1).unwrap();
            journal.begin(0, &t.copy("a")).unwrap();
            drop(journal);
            let job = interrupted(&record.dir).remove(0);
            let text = job.text(&[], when);
            job.dismiss(false);
            text
        };
        assert!(text("1").contains("cannot be found"));
        fs::write(&source, "a").unwrap();
        assert!(text("2").contains("old place only"));
        fs::write(&target, "a").unwrap();
        assert!(text("3").contains("Compare them"));
        fs::remove_file(&source).unwrap();
        assert!(text("4").contains("has arrived"));
    }

    #[test]
    fn keeping_temporary_files_and_damaged_records() {
        let t = Temp::new("keep");
        let record = t.record();
        drop(Journal::create(&record, "7", 1).unwrap());
        let staged = t.0.join("dst").join(staged_name("7", 0));
        fs::write(&staged, "half").unwrap();
        // Even without a line for the step the file is found.
        let job = interrupted(&record.dir).remove(0);
        assert_eq!(job.temporary.len(), 1);
        job.dismiss(false);
        assert!(staged.exists());

        fs::write(record.dir.join("8.job"), [0u8; 64]).unwrap();
        fs::write(record.dir.join("notes.txt"), "not a record").unwrap();
        let mut found = interrupted(&record.dir);
        assert_eq!(found.len(), 1);
        let job = found.remove(0);
        assert!(job.text(&[], when).contains("damaged"));
        job.dismiss(true);
        assert!(interrupted(&record.dir).is_empty());
        assert!(interrupted(&t.0.join("none")).is_empty());
    }
}
