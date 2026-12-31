//! Runs the steps of a [`Plan`](crate::jobs::plan::Plan) on a worker thread.
//!
//! Safety rules, in the order a file goes through them:
//! 1. The source must still look as it did while planning.
//! 2. The copy is written beside its target under a temporary name, so the
//!    target never holds half a file.
//! 3. The copy is verified: size and time by default, every byte on request.
//! 4. The target must still be what the user approved replacing, or still
//!    absent. Then the copy is renamed into place.
//! 5. For a move, the source is removed last: once the copy is on the disk,
//!    and only if it did not change meanwhile and nothing was lost on the way
//!    (such as extra data streams on a FAT drive). The next file is copied
//!    while the disk is still busy with this one.
//!
//! Where the operations allow it, as with servers, several files are under
//! way at a time, each on a thread of its own. Everything else, including the
//! questions and the report, stays with the job's thread.
//!
//! A step that fails asks what to do through [`Job::question`]: retry, skip
//! or stop. Steps that depend on a folder that could not be made are left
//! out. Cancelling ends the current file's copy and removes its temporary
//! file; what was completed stays.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::jobs::journal::{self, Journal, Record};
use crate::jobs::parallel::Seat;
use crate::jobs::plan::{Inside, NodeKind, Stamp, Step, Steps, Totals, kind_of};
use crate::panel::entry::Entry;
use crate::panel::loader::{Enumerator, Waker};
use crate::remote::device;
use crate::remote::device::Shown;
use crate::tuning;

/// What a copy could not carry over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Losses {
    /// Data that exists only in the source. A move keeps the source then.
    pub data: Vec<String>,
    /// Lesser things, such as the mark of a downloaded file.
    pub details: Vec<String>,
}

impl Losses {
    fn all(self) -> Vec<String> {
        self.data.into_iter().chain(self.details).collect()
    }
}

/// What a copy keeps beyond contents, times, attributes, data streams and
/// links, which are always kept. All off by default, as in Explorer. A move
/// by renaming keeps everything anyway.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Keep {
    /// Permissions set on the item itself. Off: only those that the new
    /// folder hands down.
    pub permissions: bool,
    /// Whether the item is sparse or compressed. Off: never sparse, and
    /// compressed when the new folder is.
    pub storage: bool,
    /// Names of one file stay names of one file, among those copied
    /// together. Off: each becomes a file of its own.
    pub hard_links: bool,
}

/// Tells whether two names are the same file. Volume, then file number.
pub type FileId = (u64, [u8; 16]);

/// The file operations a job needs from the platform.
pub trait FileOps: Enumerator {
    /// Copies a file with its times, attributes and streams to `staged`,
    /// which must not exist. `durable`: flush it to the disk at once, as
    /// with [`FileOps::flush`]. `progress` gets the bytes copied so far and
    /// returns `false` to stop.
    fn copy_file(
        &self,
        source: &Path,
        staged: &Path,
        durable: bool,
        keep: Keep,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<Losses>;

    /// Waits until the file is on the disk.
    fn flush(&self, path: &Path) -> io::Result<()> {
        File::options().write(true).open(path)?.sync_all()
    }

    /// Puts the steps in the order that suits these operations best, before
    /// the first is run. Folders still come before their contents.
    fn arrange(&self, steps: &mut Vec<Step>) {
        let _ = steps;
    }

    /// How many of these files may be copied at a time.
    fn at_once(&self, steps: &[Step]) -> usize {
        let _ = steps;
        1
    }

    /// The file's stamp when it is in an archive or on a device, where the
    /// file system cannot tell; `None` for ordinary files.
    fn archived(&self, path: &Path) -> io::Result<Option<Stamp>> {
        let _ = path;
        Ok(None)
    }

    /// Whether `copy` has the contents of `source`; `None` when both are
    /// ordinary files, which are compared without this. `go_on` is asked
    /// from time to time; when it returns `false` the result is an error.
    fn compare_archived(
        &self,
        source: &Path,
        copy: &Path,
        go_on: &dyn Fn() -> bool,
    ) -> io::Result<Option<bool>> {
        let _ = (source, copy, go_on);
        Ok(None)
    }

    /// Gives `target`, just unpacked from `archive`, the time and attributes
    /// of `entry`, and passes on the mark of a downloaded archive.
    fn finish_unpacked(&self, archive: &Path, target: &Path, entry: &Entry) -> io::Result<Losses> {
        let _ = archive;
        if let (Some(time), false) = (entry.modified(), entry.is_dir()) {
            File::options()
                .write(true)
                .open(target)?
                .set_modified(time)?;
        }
        Ok(Losses::default())
    }

    /// Gives `new`, which is about to replace file `old`, what a rewritten
    /// file should keep: permissions, streams, creation time, attributes.
    fn take_after(&self, old: &Path, new: &Path) -> io::Result<Losses> {
        let _ = (old, new);
        Ok(Losses::default())
    }

    /// How many names the file has, and its identity if the system tells.
    fn identity(&self, path: &Path) -> io::Result<(u32, Option<FileId>)>;

    /// Whether `a` and `A` are two names in folder `dir`.
    fn case_sensitive(&self, dir: &Path) -> bool {
        let _ = dir;
        false
    }

    /// Makes `name`, which must not exist, another name of file `existing`.
    fn hard_link(&self, existing: &Path, name: &Path) -> io::Result<()>;

    /// Renames within a volume; never copies. Without `replace` it must
    /// fail when `target` exists.
    fn rename(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()>;

    /// Makes the same link at `target`, which must not exist.
    fn copy_link(&self, source: &Path, target: &Path) -> io::Result<()>;

    /// Gives `target` the times and attributes of folder `source`.
    /// `modified` is the time from before a move began to empty the source.
    fn finish_folder(
        &self,
        source: &Path,
        target: &Path,
        modified: Option<SystemTime>,
        keep: Keep,
    ) -> io::Result<Losses>;

    /// Makes a file read-only or not; returns whether it was.
    fn set_protected(&self, path: &Path, on: bool) -> io::Result<bool> {
        let _ = (path, on);
        Ok(false)
    }

    /// Removes a file, also a read-only one.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Removes a folder only if it is empty.
    fn remove_folder(&self, path: &Path) -> io::Result<()>;

    /// Removes a link, not what it leads to.
    fn remove_link(&self, path: &Path) -> io::Result<()>;

    /// Moves an item to the Recycle Bin, a link without what it leads to.
    /// Never deletes for good unless the user agrees to that.
    fn recycle(&self, path: &Path) -> io::Result<()> {
        let _ = path;
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Verify {
    /// Size and modification time, which costs next to nothing.
    #[default]
    SizeAndTime,
    /// Also compare every byte. Reads both files again; Windows may answer
    /// from its cache rather than the disk.
    Contents,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    pub verify: Verify,
    pub keep: Keep,
    /// Files that cannot be opened are left out without asking, and
    /// reported at the end.
    pub skip_unreadable: bool,
    /// Replaces read-only files, too.
    pub replace_protected: bool,
}

/// Why a step failed. Its source is untouched and its target unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    SourceGone,
    SourceChanged,
    /// The file to replace is not the one that was approved.
    TargetChanged,
    TargetExists,
    /// The item to delete is not what it was, or for a folder, this in it.
    DeleteChanged(Option<PathBuf>),
    Verify(&'static str),
    Io(io::ErrorKind, String),
}

impl From<io::Error> for JobError {
    fn from(error: io::Error) -> Self {
        // Without the " (os error 32)" that Rust adds.
        let mut message = error.to_string();
        if let Some(at) = message.rfind(" (os error ") {
            message.truncate(at);
        }
        JobError::Io(error.kind(), message)
    }
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            JobError::SourceGone => "The source no longer exists.",
            JobError::SourceChanged => "The source changed after the operation was planned.",
            JobError::TargetChanged => "The file to replace changed after you approved it.",
            JobError::TargetExists => "Something with this name appeared at the destination.",
            JobError::DeleteChanged(None) => {
                "It changed after the comparison, so it was not deleted."
            }
            JobError::DeleteChanged(Some(inside)) => {
                return write!(
                    f,
                    "Not deleted, because this in it is new or changed: {}",
                    inside.shown()
                );
            }
            JobError::Verify(what) => return write!(f, "The copy does not match: {what}."),
            JobError::Io(_, message) => message,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// `None` for a missing destination folder that could not be made.
    pub source: Option<PathBuf>,
    pub target: PathBuf,
    pub error: JobError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Retry,
    Skip,
    /// Skip this and every later failure without asking.
    SkipAll,
    Stop,
}

/// Why a moved item's source is still there although its copy is in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    Changed,
    WouldLose(Vec<String>),
    /// Also a folder that is not empty.
    CannotRemove(String),
    /// Nobody knows whether the copy is on the disk.
    NotWritten(String),
}

/// A moved file whose copy is in place. The original goes once the copy is
/// on the disk, which may take as long as copying it did.
struct Moved {
    source: PathBuf,
    target: PathBuf,
    /// What the original was when it was copied.
    before: Stamp,
    /// Whether the copy was flushed already.
    written: bool,
}

/// Lets a thread of its own finish moved files, so that the next one can be
/// copied meanwhile.
struct Settler {
    queue: SyncSender<Moved>,
    settled: Receiver<(PathBuf, Option<Kept>)>,
    waiting: usize,
}

/// Removes the original of a moved file, or tells why it is still there.
fn settle(ops: &dyn FileOps, moved: &Moved) -> Option<Kept> {
    if !moved.written
        && let Err(error) = ops.flush(&moved.target)
    {
        return Some(Kept::NotWritten(JobError::from(error).to_string()));
    }
    let removed = match stamp_now(&moved.source) {
        Ok(now) if now == moved.before => ops.remove_file(&moved.source).map_err(JobError::from),
        Ok(_) => Err(JobError::SourceChanged),
        Err(error) => Err(error),
    };
    removed.err().and_then(still_there)
}

/// Why an original that could not be removed is still there, if it is.
fn still_there(error: JobError) -> Option<Kept> {
    match error {
        // Someone else removed it: nothing is kept.
        JobError::SourceGone | JobError::Io(io::ErrorKind::NotFound, _) => None,
        JobError::SourceChanged => Some(Kept::Changed),
        other => Some(Kept::CannotRemove(other.to_string())),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub done: Totals,
    /// Skipped after an error.
    pub failed: Vec<Failure>,
    pub kept: Vec<(PathBuf, Kept)>,
    /// What copies are missing, by target.
    pub lost: Vec<(PathBuf, Vec<String>)>,
    /// Temporary files that could not be removed.
    pub leftovers: Vec<PathBuf>,
    /// Steps not run: after stopping, or inside a folder that failed.
    pub not_run: usize,
    pub cancelled: bool,
    pub elapsed: Duration,
}

impl Report {
    /// Whether the user has to know more than that it ended.
    pub fn is_clean(&self) -> bool {
        !self.cancelled
            && self.failed.is_empty()
            && self.kept.is_empty()
            && self.lost.is_empty()
            && self.leftovers.is_empty()
            && self.not_run == 0
    }

    /// How far it came, in a sentence. `one` and `many` name what was
    /// counted and `done` what happened to it: "item", "items", "moved".
    pub fn summary(&self, total: u64, [one, many, done]: [&str; 3]) -> String {
        let count = self.done.items();
        let stopped = if self.cancelled { "Stopped. " } else { "" };
        let noun = |n| if n == 1 { one } else { many };
        let was = if count == 1 { "was" } else { "were" };
        if count == 0 {
            format!("{stopped}Nothing was {done}.")
        } else if count >= total {
            format!("{stopped}{count} {} {was} {done}.", noun(count))
        } else {
            let rest = if self.cancelled {
                " The rest was left alone."
            } else {
                ""
            };
            format!(
                "{stopped}{count} of {total} {} {was} {done}.{rest}",
                noun(total)
            )
        }
    }

    /// What did not go as planned, in paragraphs with a heading each. Empty
    /// if there is nothing of the kind.
    pub fn details(&self) -> String {
        const SHOWN: usize = 200;
        let mut text = String::new();
        let mut section = |title: &str, lines: Vec<String>| {
            if lines.is_empty() {
                return;
            }
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(title);
            for line in lines.iter().take(SHOWN) {
                text.push_str("\n    ");
                text.push_str(line);
            }
            if lines.len() > SHOWN {
                text.push_str(&format!("\n    and {} more", lines.len() - SHOWN));
            }
        };
        section(
            "Not done:",
            self.failed
                .iter()
                .map(|f| {
                    let path = f.source.as_ref().unwrap_or(&f.target);
                    format!("{} - {}", path.shown(), f.error)
                })
                .collect(),
        );
        section(
            "Copied, but the original is still there:",
            self.kept
                .iter()
                .map(|(path, kept)| {
                    let why = match kept {
                        Kept::Changed => "it changed meanwhile".to_owned(),
                        Kept::WouldLose(what) => format!("the copy lacks {}", what.join(", ")),
                        Kept::CannotRemove(error) => error.clone(),
                        Kept::NotWritten(error) => {
                            format!("the copy may not be on the disk yet: {error}")
                        }
                    };
                    format!("{} - {why}", path.shown())
                })
                .collect(),
        );
        section(
            "Copied without:",
            self.lost
                .iter()
                .map(|(path, what)| format!("{} - {}", path.shown(), what.join(", ")))
                .collect(),
        );
        section(
            "Temporary files that could not be removed:",
            self.leftovers.iter().map(|path| path.shown()).collect(),
        );
        text
    }
}

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub steps: usize,
    /// Files, links and whole renamed folders dealt with, as counted by
    /// [`Totals::items`].
    pub items: u64,
    /// Bytes dealt with, including those of skipped files.
    pub bytes: u64,
    pub current: PathBuf,
    /// Where that goes; empty when it goes nowhere.
    pub target: PathBuf,
    /// Of all files that are being copied now.
    pub current_bytes: u64,
    pub current_size: u64,
    /// How many files are being copied now, if it is more than one.
    pub at_once: usize,
}

#[derive(Debug, Default)]
pub(crate) struct State {
    pub progress: Progress,
    /// The bytes of each of them, by step.
    flying: Vec<(usize, u64)>,
    question: Option<Failure>,
    answer: Option<Answer>,
    report: Option<Report>,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub cancel: AtomicBool,
    state: Mutex<State>,
    answered: Condvar,
    /// Quick to look at; `pause` is what counts.
    paused: AtomicBool,
    pause: Mutex<bool>,
    resumed: Condvar,
}

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Notes how far the file of step `index` is.
    fn fly(&self, index: usize, bytes: u64) {
        let mut state = self.lock();
        match state.flying.iter_mut().find(|(step, _)| *step == index) {
            Some((_, now)) => *now = bytes,
            None => return state.progress.current_bytes = bytes,
        }
        state.progress.current_bytes = state.flying.iter().map(|(_, bytes)| bytes).sum();
    }

    /// Whether to stop. Work asks this between any two pieces, so a paused
    /// job waits in here. Never call it with the state locked.
    pub fn cancelled(&self) -> bool {
        if self.paused.load(Ordering::Relaxed) {
            let mut pause = self.pause.lock().unwrap_or_else(|e| e.into_inner());
            while *pause && !self.cancel.load(Ordering::Relaxed) {
                pause = self.resumed.wait(pause).unwrap_or_else(|e| e.into_inner());
            }
        }
        self.cancel.load(Ordering::Relaxed)
    }

    fn pause(&self, on: bool) {
        *self.pause.lock().unwrap_or_else(|e| e.into_inner()) = on;
        self.paused.store(on, Ordering::Relaxed);
        self.resumed.notify_all();
    }

    fn cancel(&self) {
        // Under the lock, so a worker about to wait cannot miss it.
        let state = self.lock();
        self.cancel.store(true, Ordering::Relaxed);
        drop(state);
        self.answered.notify_all();
        // Under its lock for the same reason.
        drop(self.pause.lock().unwrap_or_else(|e| e.into_inner()));
        self.resumed.notify_all();
    }
}

/// A running or finished job. Dropping it cancels.
pub struct Job {
    totals: Totals,
    steps: usize,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").finish_non_exhaustive()
    }
}

impl Job {
    /// Starts on a new thread. `waker` is called from it when a question is
    /// waiting and when the job has ended; poll [`Job::progress`] for the
    /// rest.
    /// `record` keeps a journal while the job runs (see [`crate::jobs::journal`]);
    /// a journal that cannot be written does not stop the job.
    pub fn start(
        steps: Steps,
        ops: Arc<dyn FileOps>,
        options: Options,
        record: Option<Record>,
        waker: Waker,
    ) -> io::Result<Job> {
        Self::spawn(steps, ops, options, waker, move |runner, steps| {
            runner.run(steps, record.as_ref())
        })
    }

    pub(crate) fn spawn(
        mut steps: Steps,
        ops: Arc<dyn FileOps>,
        options: Options,
        waker: Waker,
        run: impl FnOnce(Runner, &[Step]) -> Report + Send + 'static,
    ) -> io::Result<Job> {
        let shared = Arc::new(Shared::default());
        let job = Job {
            totals: steps.totals,
            steps: steps.steps.len(),
            shared: shared.clone(),
        };
        thread::Builder::new()
            .name("file-job".to_owned())
            .spawn(move || {
                ops.arrange(&mut steps.steps);
                let runner = Runner::new(&*ops, options, &shared, &*waker);
                let report = run(runner, &steps.steps);
                shared.lock().report = Some(report);
                waker();
            })?;
        Ok(job)
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }

    pub fn step_count(&self) -> usize {
        self.steps
    }

    pub fn progress(&self) -> Progress {
        self.shared.lock().progress.clone()
    }

    /// The failure the job is waiting on, if any.
    pub fn question(&self) -> Option<Failure> {
        self.shared.lock().question.clone()
    }

    pub fn answer(&self, answer: Answer) {
        let mut state = self.shared.lock();
        if state.question.take().is_some() {
            state.answer = Some(answer);
            self.shared.answered.notify_all();
        }
    }

    pub fn cancel(&self) {
        self.shared.cancel();
    }

    /// Halts the job at its next piece of work, or lets it go on.
    pub fn pause(&self, on: bool) {
        self.shared.pause(on);
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    /// Set once the job has ended.
    pub fn report(&self) -> Option<Report> {
        self.shared.lock().report.clone()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// How a step ended early.
pub(crate) enum Halt {
    Cancelled,
    Failed(JobError),
}

impl Halt {
    /// Whether it was the connection to a server that failed.
    fn is_lost(&self) -> bool {
        use io::ErrorKind::{ConnectionAborted, NotConnected};
        matches!(
            self,
            Halt::Failed(JobError::Io(ConnectionAborted | NotConnected, _))
        )
    }
}

impl<E: Into<JobError>> From<E> for Halt {
    fn from(error: E) -> Self {
        Halt::Failed(error.into())
    }
}

pub(crate) struct Runner<'a> {
    pub ops: &'a dyn FileOps,
    options: Options,
    pub shared: &'a Shared,
    waker: &'a (dyn Fn() + Send + Sync),
    pub report: Report,
    skip_all: bool,
    /// The file that is being copied goes away.
    moving: bool,
    /// Target folders that do not exist because making them failed.
    unmade: HashSet<PathBuf>,
    /// Their sources, which a move must not remove, even when empty.
    unmoved: HashSet<PathBuf>,
    /// Modification times of source folders when their copies were made.
    folder_times: HashMap<PathBuf, SystemTime>,
    /// Copies of files with several names, by the source's identity.
    copied: HashMap<FileId, PathBuf>,
    /// Without it, moved files are finished one after the other.
    settler: Option<Settler>,
    /// An unfinished copy that trying again goes on with.
    part: Option<PathBuf>,
    /// Part of the temporary names, unique to this job.
    pub tag: String,
    pub journal: Option<Journal>,
}

impl<'a> Runner<'a> {
    pub fn new(
        ops: &'a dyn FileOps,
        options: Options,
        shared: &'a Shared,
        waker: &'a (dyn Fn() + Send + Sync),
    ) -> Self {
        static JOBS: AtomicU64 = AtomicU64::new(0);
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        Self {
            ops,
            options,
            shared,
            waker,
            report: Report::default(),
            skip_all: false,
            moving: false,
            unmade: HashSet::new(),
            unmoved: HashSet::new(),
            folder_times: HashMap::new(),
            copied: HashMap::new(),
            settler: None,
            part: None,
            tag: format!(
                "{:x}-{time:x}-{:x}",
                std::process::id(),
                JOBS.fetch_add(1, Ordering::Relaxed)
            ),
            journal: None,
        }
    }

    fn run(mut self, steps: &[Step], record: Option<&Record>) -> Report {
        // The names of one file have to be copied one after the other.
        if !self.options.keep.hard_links {
            let at_once = self.ops.at_once(steps);
            if at_once > 1 {
                return self.run_several(steps, record, at_once);
            }
        }
        let moves =
            |step: &Step| matches!(step, Step::CopyFile { remove_source, .. } if *remove_source);
        if !steps.iter().any(moves) {
            return self.run_all(steps, record);
        }
        thread::scope(|scope| {
            let ops = self.ops;
            let (queue, work) =
                mpsc::sync_channel::<Moved>(tuning::numbers().transfer_settling as usize);
            let (tell, settled) = mpsc::channel();
            let settling = thread::Builder::new()
                .name("file-job-settle".to_owned())
                .spawn_scoped(scope, move || {
                    for moved in work {
                        let kept = settle(ops, &moved);
                        if tell.send((moved.source, kept)).is_err() {
                            break;
                        }
                    }
                });
            if settling.is_ok() {
                self.settler = Some(Settler {
                    queue,
                    settled,
                    waiting: 0,
                });
            }
            self.run_all(steps, record)
        })
    }

    /// Waits until the originals of all files moved so far are dealt with.
    fn settle_all(&mut self) {
        let Some(settler) = &mut self.settler else {
            return;
        };
        for _ in 0..std::mem::take(&mut settler.waiting) {
            let Ok((source, kept)) = settler.settled.recv() else {
                break;
            };
            self.report.kept.extend(kept.map(|kept| (source, kept)));
        }
    }

    /// Removes the original of a moved file, now or soon.
    fn settle(&mut self, moved: Moved) {
        let moved = match &mut self.settler {
            Some(settler) => match settler.queue.send(moved) {
                Ok(()) => {
                    settler.waiting += 1;
                    return;
                }
                Err(unsent) => unsent.0,
            },
            None => moved,
        };
        let kept = settle(self.ops, &moved);
        self.report
            .kept
            .extend(kept.map(|kept| (moved.source, kept)));
    }

    fn run_all(mut self, steps: &[Step], record: Option<&Record>) -> Report {
        self.journal = record.and_then(|r| Journal::create(r, &self.tag, steps.len()).ok());
        let started = Instant::now();
        let (mut bytes, mut items) = (0, 0);
        for (index, step) in steps.iter().enumerate() {
            let (current, target, size) = step.paths();
            self.shared.lock().progress = Progress {
                steps: index,
                items,
                bytes,
                current: current.to_path_buf(),
                target: target.to_path_buf(),
                current_bytes: 0,
                current_size: size,
                at_once: 0,
            };
            self.look_ahead(steps, index);
            if self.shared.cancelled() || !self.run_recorded(index, step) {
                self.report.cancelled = true;
                self.report.not_run += steps.len() - index;
                break;
            }
            bytes = bytes.saturating_add(size);
            items += step.items();
            let mut state = self.shared.lock();
            state.progress.steps = index + 1;
            state.progress.items = items;
            state.progress.bytes = bytes;
            state.progress.current_bytes = 0;
            state.progress.current_size = 0;
        }
        self.settle_all();
        self.report.elapsed = started.elapsed();
        if let Some(journal) = self.journal.take() {
            journal.close();
        }
        self.report
    }

    /// Whether a folder about to be finished goes away.
    fn look_ahead(&mut self, steps: &[Step], index: usize) {
        if let Step::FinishFolder { source, .. } = &steps[index] {
            let next = steps.get(index + 1);
            self.moving =
                matches!(next, Some(Step::RemoveFolder { source: gone }) if gone == source);
        }
    }

    /// Whether the step depends on a folder that could not be made.
    pub fn blocked(&self, step: &Step) -> bool {
        match step {
            Step::RemoveFolder { source } => self.unmoved.contains(source),
            Step::Recycle { .. } => false,
            Step::MakeFolder { target, .. }
            | Step::CopyFile { target, .. }
            | Step::CopyLink { target, .. }
            | Step::Rename { target, .. }
            | Step::FinishFolder { target, .. } => {
                !self.unmade.is_empty() && target.ancestors().any(|a| self.unmade.contains(a))
            }
        }
    }

    pub fn unmade(&mut self, step: &Step) {
        if let Step::MakeFolder { source, target } = step {
            self.unmade.insert(target.clone());
            self.unmoved.extend(source.clone());
        }
    }

    /// Runs a step with a line in the journal before and after. A journal
    /// that cannot be written, say on a full disk, must not stop the job.
    fn run_recorded(&mut self, index: usize, step: &Step) -> bool {
        if let Some(journal) = &mut self.journal {
            let _ = journal.begin(index, step);
        }
        let before = self.report.failed.len() + self.report.not_run;
        let go_on = self.run_step(index, step);
        let done = go_on && before == self.report.failed.len() + self.report.not_run;
        if let Some(journal) = &mut self.journal {
            let _ = journal.end(index, done);
        }
        go_on
    }

    /// Returns `false` to stop the job.
    fn run_step(&mut self, index: usize, step: &Step) -> bool {
        if self.blocked(step) {
            self.report.not_run += 1;
            self.unmade(step);
            return true;
        }
        loop {
            let result = self.execute(index, step);
            if let ControlFlow::Break(go_on) = self.settle_step(step, result) {
                return go_on;
            }
        }
    }

    /// Deals with how a step ended. Goes on when it shall be tried again;
    /// otherwise whether the job goes on.
    fn settle_step(&mut self, step: &Step, result: Result<(), Halt>) -> ControlFlow<bool> {
        let error = match result {
            Ok(()) => return ControlFlow::Break(true),
            Err(Halt::Cancelled) => return ControlFlow::Break(false),
            // Stopped meanwhile: no news, and no question.
            Err(Halt::Failed(_)) if self.shared.cancel.load(Ordering::Relaxed) => {
                self.drop_part();
                return ControlFlow::Break(false);
            }
            Err(Halt::Failed(error)) => error,
        };
        {
            let (source, target) = match step {
                Step::MakeFolder { source, target } => (source.clone(), target),
                Step::CopyFile { source, target, .. }
                | Step::CopyLink { source, target, .. }
                | Step::Rename { source, target, .. }
                | Step::FinishFolder { source, target } => (Some(source.clone()), target),
                Step::RemoveFolder { source } => (Some(source.clone()), source),
                Step::Recycle { target, .. } => (None, target),
            };
            let failure = Failure {
                source,
                target: target.clone(),
                error,
            };
            let answer = self.ask(&failure);
            if answer != Answer::Retry {
                self.drop_part();
            }
            match answer {
                Answer::Retry => {}
                Answer::Skip | Answer::SkipAll => {
                    self.report.failed.push(failure);
                    self.unmade(step);
                    return ControlFlow::Break(true);
                }
                Answer::Stop => {
                    // Counted as failed, not as "not run", so step on.
                    self.report.failed.push(failure);
                    self.unmade(step);
                    self.shared.cancel.store(true, Ordering::Relaxed);
                    self.report.cancelled = true;
                    return ControlFlow::Break(true);
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Runs the steps with up to `at_once` files under way. Folders are made
    /// meanwhile; one is finished when all steps before that are done. What
    /// is neither waits for the files.
    fn run_several(mut self, steps: &[Step], record: Option<&Record>, at_once: usize) -> Report {
        self.journal = record.and_then(|r| Journal::create(r, &self.tag, steps.len()).ok());
        let started = Instant::now();
        let mut done = 0;
        thread::scope(|scope| {
            let (tell, landed) = mpsc::channel::<Landed>();
            let mut flying: Vec<usize> = Vec::new();
            let mut later: VecDeque<usize> = VecDeque::new();
            // `None` starts nothing more, but lands what is under way.
            let mut next = Some(0);
            loop {
                if self.shared.cancelled() {
                    next = None;
                    later.clear();
                }
                // Folders whose contents are done.
                while let Some(&index) = later.front()
                    && flying.iter().all(|&other| other > index)
                {
                    later.pop_front();
                    self.look_ahead(steps, index);
                    self.shared.lock().progress.current = steps[index].paths().0.to_path_buf();
                    if !self.run_recorded(index, &steps[index]) {
                        next = None;
                        later.clear();
                        break;
                    }
                    done += 1;
                    self.count(&steps[index], done);
                }
                let mut seat = None;
                let index = next.filter(|&index| match steps.get(index) {
                    None => false,
                    Some(Step::MakeFolder { .. }) => true,
                    Some(Step::FinishFolder { .. } | Step::RemoveFolder { .. }) => true,
                    Some(step @ Step::CopyFile { .. }) => {
                        self.blocked(step)
                            || flying.is_empty()
                            || flying.len() < at_once && {
                                seat = Seat::take(at_once);
                                seat.is_some()
                            }
                    }
                    Some(_) => flying.is_empty() && later.is_empty(),
                });
                if let Some(index) = index {
                    next = Some(index + 1);
                    let step = &steps[index];
                    match step {
                        Step::FinishFolder { .. } | Step::RemoveFolder { .. } => {
                            later.push_back(index);
                        }
                        Step::CopyFile { .. } if !self.blocked(step) => {
                            if let Some(journal) = &mut self.journal {
                                let _ = journal.begin(index, step);
                            }
                            flying.push(index);
                            self.take_off(step, index);
                            let child = self.child(None);
                            launch(scope, child, index, step, seat, tell.clone());
                        }
                        _ => {
                            let (current, target, _) = step.paths();
                            {
                                let progress = &mut self.shared.lock().progress;
                                progress.current = current.to_path_buf();
                                progress.target = target.to_path_buf();
                            }
                            if self.run_recorded(index, step) {
                                done += 1;
                                self.count(step, done);
                            } else {
                                next = None;
                            }
                        }
                    }
                    continue;
                }
                if flying.is_empty() {
                    if later.is_empty() {
                        break;
                    }
                    continue;
                }
                let Ok(land) = landed.recv() else {
                    break;
                };
                let step = &steps[land.index];
                self.part = land.part;
                self.add(land.report);
                match self.settle_step(step, land.result) {
                    ControlFlow::Continue(()) => {
                        let part = self.part.take();
                        let child = self.child(part);
                        launch(scope, child, land.index, step, land.seat, tell.clone());
                    }
                    ControlFlow::Break(go_on) => {
                        flying.retain(|&index| index != land.index);
                        self.land(land.index);
                        if let Some(journal) = &mut self.journal {
                            let _ = journal.end(land.index, land.succeeded);
                        }
                        if go_on {
                            done += 1;
                            self.count(step, done);
                        } else {
                            next = None;
                            later.clear();
                        }
                    }
                }
            }
        });
        if done < steps.len() {
            self.report.cancelled = true;
            self.report.not_run += steps.len() - done;
        }
        self.report.elapsed = started.elapsed();
        if let Some(journal) = self.journal.take() {
            journal.close();
        }
        self.report
    }

    /// The same for one file of this job, on another thread.
    fn child(&self, part: Option<PathBuf>) -> Runner<'a> {
        Runner {
            tag: self.tag.clone(),
            part,
            ..Runner::new(self.ops, self.options, self.shared, self.waker)
        }
    }

    /// Adds what a child did.
    fn add(&mut self, more: Report) {
        let done = &mut self.report.done;
        done.files += more.done.files;
        done.bytes = done.bytes.saturating_add(more.done.bytes);
        self.report.kept.extend(more.kept);
        self.report.lost.extend(more.lost);
        self.report.leftovers.extend(more.leftovers);
    }

    /// Shows that a file is being copied.
    fn take_off(&self, step: &Step, index: usize) {
        let (current, target, size) = step.paths();
        let mut state = self.shared.lock();
        state.flying.push((index, 0));
        let progress = &mut state.progress;
        progress.current = current.to_path_buf();
        progress.target = target.to_path_buf();
        progress.current_size += size;
        progress.at_once += 1;
    }

    fn land(&self, index: usize) {
        let mut state = self.shared.lock();
        state.flying.retain(|(step, _)| *step != index);
        state.progress.current_bytes = state.flying.iter().map(|(_, bytes)| bytes).sum();
        state.progress.at_once = state.flying.len();
    }

    /// Counts a step that was dealt with.
    fn count(&self, step: &Step, done: usize) {
        let size = step.paths().2;
        let mut state = self.shared.lock();
        let progress = &mut state.progress;
        progress.steps = done;
        progress.items += step.items();
        progress.bytes = progress.bytes.saturating_add(size);
        if matches!(step, Step::CopyFile { .. }) {
            progress.current_size = progress.current_size.saturating_sub(size);
        }
    }

    /// Whether a step failed because its file cannot be opened.
    fn unreadable(&self, failure: &Failure) -> bool {
        failure.source.as_ref().is_some_and(|source| {
            matches!(self.ops.archived(source), Ok(None))
                && std::fs::symlink_metadata(source).is_ok_and(|m| m.is_file())
                && File::open(source).is_err()
        })
    }

    /// Waits for the user's answer to a failure.
    pub fn ask(&mut self, failure: &Failure) -> Answer {
        if self.skip_all || self.options.skip_unreadable && self.unreadable(failure) {
            return Answer::Skip;
        }
        {
            let mut state = self.shared.lock();
            state.answer = None;
            state.question = Some(failure.clone());
        }
        (self.waker)();
        let mut state = self.shared.lock();
        let answer = loop {
            if let Some(answer) = state.answer.take() {
                break answer;
            }
            if self.shared.cancel.load(Ordering::Relaxed) {
                state.question = None;
                break Answer::Stop;
            }
            state = self
                .shared
                .answered
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        };
        drop(state);
        self.skip_all |= answer == Answer::SkipAll;
        answer
    }

    fn execute(&mut self, index: usize, step: &Step) -> Result<(), Halt> {
        // The others may need the originals gone, such as removing a folder.
        if !matches!(
            step,
            Step::CopyFile { .. } | Step::MakeFolder { .. } | Step::FinishFolder { .. }
        ) {
            self.settle_all();
        }
        match step {
            Step::MakeFolder { source, target } => {
                if let Some(source) = source
                    && !device::is_on(source)
                    && let Ok(time) = std::fs::metadata(source).and_then(|m| m.modified())
                {
                    self.folder_times.insert(source.clone(), time);
                }
                let made = if device::is_on(target) {
                    device::make_folder(target)
                } else {
                    std::fs::create_dir(target)
                };
                match made {
                    Ok(()) => {}
                    // Only the destination itself may turn up meanwhile; a
                    // folder of the plan would be merged without asking.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        if source.is_some() || !is_folder(target) {
                            return Err(JobError::TargetExists.into());
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
                self.report.done.folders += 1;
            }
            Step::CopyFile {
                source,
                target,
                stamp,
                replace,
                remove_source,
            } => {
                self.copy(index, source, target, *stamp, *replace, *remove_source)?;
                self.report.done.files += 1;
                self.report.done.bytes = self.report.done.bytes.saturating_add(stamp.size);
            }
            Step::CopyLink {
                source,
                target,
                remove_source,
            } => {
                check_link(source)?;
                self.ops.copy_link(source, target).map_err(taken)?;
                self.report.done.links += 1;
                if *remove_source {
                    let removed = match check_link(source) {
                        Ok(()) => self.ops.remove_link(source).map_err(JobError::from),
                        Err(error) => Err(error),
                    };
                    self.keep_on_error(source, removed);
                }
            }
            Step::Rename {
                source,
                target,
                kind,
                stamp,
                replace,
            } => {
                match kind {
                    NodeKind::Link => check_link(source)?,
                    NodeKind::File => {
                        self.check_file(source, *stamp, JobError::SourceChanged)?;
                    }
                    NodeKind::Folder => {
                        let there = match device::is_on(source) {
                            true => is_folder(source),
                            false => real_metadata(source)?.is_dir(),
                        };
                        if !there {
                            return Err(JobError::SourceChanged.into());
                        }
                    }
                }
                self.check_target(target, *replace)?;
                self.place(source, target, replace.is_some())?;
                self.report.done.renames += 1;
            }
            Step::FinishFolder { source, target } => {
                // The contents are safe: report, rather than fail.
                let modified = self.folder_times.get(source).copied();
                let mut keep = self.options.keep;
                keep.permissions |= self.moving && device::abilities(source).copies;
                let lost = match self.ops.finish_folder(source, target, modified, keep) {
                    Ok(losses) => {
                        if !losses.data.is_empty() {
                            self.unmoved.insert(source.clone());
                            self.report
                                .kept
                                .push((source.clone(), Kept::WouldLose(losses.data.clone())));
                        }
                        losses.all()
                    }
                    Err(error) => vec![format!("times and attributes ({error})")],
                };
                self.note_lost(target, lost);
            }
            Step::RemoveFolder { source } => {
                let removed = self.ops.remove_folder(source).map_err(JobError::from);
                self.keep_on_error(source, removed);
            }
            Step::Recycle {
                target,
                kind,
                stamp,
                inside,
            } => self.recycle(target, *kind, *stamp, inside)?,
        }
        Ok(())
    }

    fn recycle(
        &mut self,
        target: &Path,
        kind: NodeKind,
        stamp: Stamp,
        inside: &[Inside],
    ) -> Result<(), Halt> {
        if device::is_on(target) {
            return self.delete_there(target, kind, stamp, inside);
        }
        let metadata = match real_metadata(target) {
            Ok(metadata) => metadata,
            // Someone else deleted it.
            Err(JobError::SourceGone) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let changed = JobError::DeleteChanged(None);
        let is_link = metadata.file_type().is_symlink();
        match kind {
            NodeKind::File => drop(self.check_file(target, Some(stamp), changed)?),
            NodeKind::Link if is_link => {}
            NodeKind::Folder if metadata.is_dir() && !is_link => {
                self.check_inside(target, inside)?;
            }
            _ => return Err(changed.into()),
        }
        self.ops.recycle(target)?;
        if real_metadata(target).is_ok() {
            return Err(io::Error::other("It is still there.").into());
        }
        self.report.done.recycled += 1 + inside.len() as u64;
        Ok(())
    }

    /// The same on a server, which has no Recycle Bin.
    fn delete_there(
        &mut self,
        target: &Path,
        kind: NodeKind,
        stamp: Stamp,
        inside: &[Inside],
    ) -> Result<(), Halt> {
        let Some(entry) = device::stat(target)? else {
            return Ok(());
        };
        let folder = target.parent().unwrap_or(target);
        let changed = JobError::DeleteChanged(None);
        if kind_of(folder, &entry)? != kind {
            return Err(changed.into());
        }
        match kind {
            NodeKind::File if Stamp::of(&entry) != stamp => return Err(changed.into()),
            NodeKind::Folder => self.check_inside(target, inside)?,
            _ => {}
        }
        let failed = device::delete(target, &mut |_| !self.shared.cancelled());
        if self.shared.cancelled() {
            return Err(Halt::Cancelled);
        }
        if let Some((path, error)) = failed?.into_iter().next() {
            let text = format!("{}: {error}", path.shown());
            return Err(io::Error::new(error.kind(), text).into());
        }
        self.report.done.recycled += 1 + inside.len() as u64;
        Ok(())
    }

    /// Whether a folder holds nothing but what is `known`. What is gone
    /// meanwhile does not matter.
    fn check_inside(&self, folder: &Path, known: &[Inside]) -> Result<(), Halt> {
        let known: HashMap<&Path, &Inside> = known.iter().map(|i| (&*i.path, i)).collect();
        let mut pending = vec![PathBuf::new()];
        while let Some(below) = pending.pop() {
            let dir = folder.join(&below);
            let mut entries = Vec::new();
            self.ops.enumerate(&dir, &mut |entry| {
                entries.push(entry);
                if self.shared.cancelled() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })?;
            if self.shared.cancelled() {
                return Err(Halt::Cancelled);
            }
            for entry in entries {
                let path = below.join(entry.name());
                let changed = || JobError::DeleteChanged(Some(path.clone()));
                let kind = kind_of(&dir, &entry)?;
                let then = known.get(&*path).filter(|i| i.kind == kind);
                let then = then.ok_or_else(changed)?;
                match kind {
                    NodeKind::File if Stamp::of(&entry) != then.stamp => {
                        self.check_file(&folder.join(&path), Some(then.stamp), changed())?;
                    }
                    NodeKind::Folder => pending.push(path),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn note_lost(&mut self, target: &Path, lost: Vec<String>) {
        if !lost.is_empty() {
            self.report.lost.push((target.to_path_buf(), lost));
        }
    }

    pub(crate) fn keep_on_error(&mut self, source: &Path, removed: Result<(), JobError>) {
        if let Err(error) = removed {
            let kept = still_there(error).map(|kept| (source.to_path_buf(), kept));
            self.report.kept.extend(kept);
        }
    }

    /// The file's stamp now, if it still is the file with `stamp`. A folder
    /// listing can lag behind the file itself, so either may match.
    fn check_file(
        &self,
        path: &Path,
        stamp: Option<Stamp>,
        changed: JobError,
    ) -> Result<Stamp, JobError> {
        let listed = match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) => self.ops.stat(dir, name)?.map(|entry| Stamp::of(&entry)),
            _ => None,
        };
        if device::is_on(path) {
            let now = listed.ok_or(JobError::SourceGone)?;
            return match stamp {
                Some(stamp) if stamp != now => Err(changed),
                _ => Ok(now),
            };
        }
        let metadata = real_metadata(path)?;
        if metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(changed);
        }
        let real = real_stamp(&metadata);
        match stamp {
            Some(_) if stamp != listed && stamp != Some(real) => Err(changed),
            _ => Ok(real),
        }
    }

    /// The stamp of a file to copy, which must still be `stamp`.
    pub fn check_source(&self, source: &Path, stamp: Stamp) -> Result<Stamp, JobError> {
        match self.archived(source)? {
            Some(now) if now == stamp => Ok(now),
            Some(_) => Err(JobError::SourceChanged),
            None => self.check_file(source, Some(stamp), JobError::SourceChanged),
        }
    }

    fn archived(&self, source: &Path) -> Result<Option<Stamp>, JobError> {
        self.ops
            .archived(source)
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => JobError::SourceGone,
                _ => error.into(),
            })
    }

    /// The target is absent, or still the file the user agreed to replace.
    fn check_target(&self, target: &Path, replace: Option<Stamp>) -> Result<(), JobError> {
        // Without `replace` the rename itself fails if something is there.
        if replace.is_some() {
            match self.check_file(target, replace, JobError::TargetChanged) {
                // It went away: nothing is lost by taking its place.
                Err(JobError::SourceGone) => {}
                other => drop(other?),
            }
        }
        Ok(())
    }

    /// Renames, also over a read-only file where the options allow it.
    fn place(&self, source: &Path, target: &Path, replace: bool) -> Result<(), JobError> {
        let opened =
            replace && self.options.replace_protected && self.ops.set_protected(target, false)?;
        let placed = self.ops.rename(source, target, replace).map_err(taken);
        if placed.is_err() && opened {
            let _ = self.ops.set_protected(target, true);
        }
        placed
    }

    /// Removes the unfinished copy, if there is one.
    fn drop_part(&mut self) {
        if let Some(part) = self.part.take() {
            self.remove_staged(part);
        }
    }

    fn remove_staged(&mut self, staged: PathBuf) {
        match self.ops.remove_file(&staged) {
            // "Not found" says little when the whole drive is gone.
            Err(error)
                if error.kind() != io::ErrorKind::NotFound
                    || !staged.parent().is_some_and(is_folder) =>
            {
                self.report.leftovers.push(staged);
            }
            _ => {}
        }
    }

    fn copy(
        &mut self,
        index: usize,
        source: &Path,
        target: &Path,
        stamp: Stamp,
        replace: Option<Stamp>,
        remove_source: bool,
    ) -> Result<(), Halt> {
        let before = self.check_source(source, stamp)?;
        self.check_target(target, replace)?;
        let on_device = device::is_on(target);
        let there = || match on_device {
            true => device::exists(target),
            false => std::fs::symlink_metadata(target).is_ok(),
        };
        if replace.is_none() && there() {
            // The rename would refuse too, but only after copying it all.
            return Err(JobError::TargetExists.into());
        }
        // Some devices cannot rename, and an unfinished file does not stay
        // there anyway.
        let whole = !device::abilities(target).shows_parts;
        let in_place = on_device && replace.is_none() && whole;
        let staged = match in_place {
            true => target.to_path_buf(),
            false => target.with_file_name(journal::staged_name(&self.tag, index)),
        };
        let copied = Cell::new(false);
        let (names, id) = if self.options.keep.hard_links {
            self.ops.identity(source)?
        } else {
            (1, None)
        };
        // Looked up whatever the count: a move takes the names away one by
        // one, so the last one is alone.
        let other = id.and_then(|id| self.copied.get(&id).cloned());
        // Kept permissions may not allow opening the copy again to flush it.
        let written = remove_source && self.options.keep.permissions;
        self.moving = remove_source;
        let result = self
            .stage(
                index,
                (source, &staged),
                before,
                written,
                other.as_deref(),
                &copied,
            )
            .and_then(|mut losses| {
                if in_place {
                    return Ok(losses);
                }
                self.check_target(target, replace)?;
                // One folder may be reached in two ways, such as with two
                // connections. Then the move would replace a file with its
                // own copy, and remove that.
                if remove_source
                    && replace.is_some()
                    && device::abilities(source).far
                    && let Some(name) = staged.file_name()
                    && device::exists(&source.with_file_name(name))
                {
                    let text = "This file and the one to replace are the same.";
                    return Err(io::Error::other(text).into());
                }
                self.place(&staged, target, replace.is_some())?;
                let mut keep = self.options.keep;
                keep.permissions |= remove_source;
                let servers = device::abilities(source).copies && device::abilities(target).copies;
                if replace.is_some() && keep.permissions && servers {
                    // On a server the new one got the owner and permissions of
                    // the one before. The file is in place, so no failure.
                    match self
                        .ops
                        .finish_folder(source, target, before.modified, keep)
                    {
                        Ok(more) => losses.details.extend(more.details),
                        Err(_) => losses.details.push("its permissions".to_owned()),
                    }
                }
                Ok(losses)
            });
        let losses = match result {
            Ok(losses) => losses,
            // A file under that name is not known to be ours.
            Err(halt) if in_place && !copied.get() => return Err(halt),
            Err(halt) => {
                let on_server =
                    device::abilities(source).resumes || device::abilities(&staged).resumes;
                if on_server && !copied.get() && halt.is_lost() {
                    // Trying again goes on from here.
                    self.part = Some(staged);
                    return Err(halt);
                }
                // A name this unique is ours even when the copy failed.
                self.part = None;
                self.remove_staged(staged);
                return Err(halt);
            }
        };
        self.part = None;
        let mut losses = losses;
        if let Some(id) = id.filter(|_| names > 1) {
            self.copied.insert(id, target.to_path_buf());
        } else if names > 1 {
            losses.details.push("its hard links".to_owned());
        }
        if remove_source {
            if losses.data.is_empty() {
                self.settle(Moved {
                    source: source.to_path_buf(),
                    target: target.to_path_buf(),
                    before,
                    written,
                });
            } else {
                self.report
                    .kept
                    .push((source.to_path_buf(), Kept::WouldLose(losses.data.clone())));
            }
        }
        self.note_lost(target, losses.all());
        Ok(())
    }

    /// Copies to the temporary name and verifies the copy. `other` is the
    /// copy of another name of the same file: a link to it will do.
    fn stage(
        &self,
        index: usize,
        (source, staged): (&Path, &Path),
        before: Stamp,
        durable: bool,
        other: Option<&Path>,
        copied: &Cell<bool>,
    ) -> Result<Losses, Halt> {
        let mut unlinked = None;
        if let Some(other) = other {
            // The copy may have been changed or removed since it was made.
            let same = real_metadata(other).is_ok_and(|m| similar(real_stamp(&m), before));
            if !same || self.ops.hard_link(other, staged).is_err() {
                unlinked = Some(format!("the hard link to {}", other.shown()));
            }
        }
        let mut losses = if other.is_some() && unlinked.is_none() {
            Losses::default()
        } else {
            let mut keep = self.options.keep;
            // What is only moved to another disk of a server stays the same.
            keep.permissions |= self.moving && device::abilities(source).copies;
            let mut progress = |bytes: u64| {
                self.shared.fly(index, bytes.min(before.size));
                !self.shared.cancelled()
            };
            let result = self
                .ops
                .copy_file(source, staged, durable, keep, &mut progress);
            copied.set(result.is_ok());
            if self.shared.cancelled() {
                return Err(Halt::Cancelled);
            }
            let mut losses = result?;
            losses.details.extend(unlinked);
            losses
        };
        let after = match self.archived(source)? {
            Some(stamp) => stamp,
            None => real_stamp(&real_metadata(source)?),
        };
        if after != before {
            return Err(JobError::SourceChanged.into());
        }
        let copy = stamp_now(staged)?;
        if copy.size != before.size {
            return Err(JobError::Verify("the size differs").into());
        }
        // An archive may give no time, and many devices keep none.
        if before.modified.is_some() && !same_time(copy, before) {
            if !device::is_on(staged) {
                return Err(JobError::Verify("the modification time differs").into());
            }
            if device::abilities(staged).keeps_dates {
                losses.details.push("its date".to_owned());
            }
        }
        if self.options.verify == Verify::Contents && !self.same_contents(source, staged)? {
            return Err(JobError::Verify("the contents differ").into());
        }
        Ok(losses)
    }

    fn same_contents(&self, a: &Path, b: &Path) -> Result<bool, Halt> {
        const CHUNK: u64 = 1 << 20;
        let go_on = || !self.shared.cancelled();
        let compared = self.ops.compare_archived(a, b, &go_on);
        if !go_on() {
            return Err(Halt::Cancelled);
        }
        if let Some(same) = compared? {
            return Ok(same);
        }
        let (mut a, mut b) = (File::open(a)?, File::open(b)?);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        loop {
            if self.shared.cancelled() {
                return Err(Halt::Cancelled);
            }
            left.clear();
            right.clear();
            (&mut a).take(CHUNK).read_to_end(&mut left)?;
            (&mut b).take(CHUNK).read_to_end(&mut right)?;
            if left != right {
                return Ok(false);
            }
            if left.is_empty() {
                return Ok(true);
            }
        }
    }
}

/// How the copy of a file on a thread of its own ended.
struct Landed {
    index: usize,
    result: Result<(), Halt>,
    succeeded: bool,
    report: Report,
    part: Option<PathBuf>,
    seat: Option<Seat>,
}

fn launch<'scope>(
    scope: &'scope thread::Scope<'scope, '_>,
    mut child: Runner<'scope>,
    index: usize,
    step: &'scope Step,
    seat: Option<Seat>,
    tell: mpsc::Sender<Landed>,
) {
    scope.spawn(move || {
        let result = child.execute(index, step);
        let _ = tell.send(Landed {
            index,
            succeeded: result.is_ok(),
            result,
            report: child.report,
            part: child.part,
            seat,
        });
    });
}

/// Reads the item itself rather than its folder's listing.
fn real_metadata(path: &Path) -> Result<std::fs::Metadata, JobError> {
    std::fs::symlink_metadata(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => JobError::SourceGone,
        _ => error.into(),
    })
}

/// Size and date of a file, also of one on a device.
fn stamp_now(path: &Path) -> Result<Stamp, JobError> {
    if !device::is_on(path) {
        return Ok(real_stamp(&real_metadata(path)?));
    }
    device::stamp(path).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => JobError::SourceGone,
        _ => error.into(),
    })
}

fn is_folder(path: &Path) -> bool {
    match device::is_on(path) {
        true => matches!(device::stat(path), Ok(Some(entry)) if entry.is_dir()),
        false => path.is_dir(),
    }
}

fn real_stamp(metadata: &std::fs::Metadata) -> Stamp {
    Stamp {
        size: metadata.len(),
        modified: metadata.modified().ok(),
    }
}

fn same_time(a: Stamp, b: Stamp) -> bool {
    match (a.modified, b.modified) {
        (Some(a), Some(b)) => {
            a.duration_since(b).unwrap_or_else(|e| e.duration())
                <= Duration::from_secs(tuning::numbers().same_time_seconds)
        }
        (a, b) => a == b,
    }
}

fn similar(a: Stamp, b: Stamp) -> bool {
    a.size == b.size && same_time(a, b)
}

fn check_link(path: &Path) -> Result<(), JobError> {
    if device::is_on(path) {
        // The rename there moves whatever has this name.
        return match device::stat(path)? {
            Some(_) => Ok(()),
            None => Err(JobError::SourceGone),
        };
    }
    if real_metadata(path)?.file_type().is_symlink() {
        Ok(())
    } else {
        Err(JobError::SourceChanged)
    }
}

fn taken(error: io::Error) -> JobError {
    match error.kind() {
        io::ErrorKind::AlreadyExists => JobError::TargetExists,
        _ => error.into(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::jobs::plan::{Choice, Destination, Links, Operation, Planner, Request, Unpack};
    use crate::panel::entry::Entry;
    use crate::panel::loader::StdEnumerator;
    use std::ffi::{OsStr, OsString};
    use std::fs;

    type Hook = Box<dyn Fn(&str, &Path) -> io::Result<()> + Send + Sync>;

    /// Plain std operations with a hook that can fail them, or change files
    /// at a chosen moment.
    pub(crate) struct Ops {
        hook: Hook,
        lose: bool,
        at_once: usize,
    }

    impl Enumerator for Ops {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            StdEnumerator.enumerate(dir, sink)
        }
        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            StdEnumerator.stat(dir, name)
        }
    }

    impl FileOps for Ops {
        fn at_once(&self, _steps: &[Step]) -> usize {
            self.at_once
        }
        fn copy_file(
            &self,
            source: &Path,
            staged: &Path,
            _durable: bool,
            _keep: Keep,
            progress: &mut dyn FnMut(u64) -> bool,
        ) -> io::Result<Losses> {
            (self.hook)("copy", source)?;
            fs::write(staged, b"half")?;
            if !progress(4) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            (self.hook)("halfway", source)?;
            fs::copy(source, staged)?;
            let time = fs::metadata(source)?.modified()?;
            File::options()
                .write(true)
                .open(staged)?
                .set_modified(time)?;
            (self.hook)("copied", staged)?;
            Ok(Losses {
                data: if self.lose {
                    vec![":extra".into()]
                } else {
                    vec![]
                },
                details: vec![],
            })
        }
        fn flush(&self, path: &Path) -> io::Result<()> {
            (self.hook)("flush", path)
        }
        fn rename(&self, source: &Path, target: &Path, replace: bool) -> io::Result<()> {
            (self.hook)("rename", target)?;
            if !replace && target.exists() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(source, target)
        }
        fn take_after(&self, old: &Path, _new: &Path) -> io::Result<Losses> {
            (self.hook)("take after", old)?;
            Ok(Losses::default())
        }
        /// Files named `twin…` pass for names of one file.
        fn identity(&self, path: &Path) -> io::Result<(u32, Option<FileId>)> {
            let twin = named(path, "twin1") || named(path, "twin2") || named(path, "twin3");
            Ok(if twin {
                (3, Some((1, [7; 16])))
            } else {
                (1, None)
            })
        }
        fn hard_link(&self, existing: &Path, name: &Path) -> io::Result<()> {
            (self.hook)("link", existing)?;
            fs::hard_link(existing, name)
        }
        fn copy_link(&self, _source: &Path, _target: &Path) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn finish_folder(
            &self,
            _source: &Path,
            target: &Path,
            _modified: Option<SystemTime>,
            _keep: Keep,
        ) -> io::Result<Losses> {
            (self.hook)("finish", target)?;
            Ok(Losses::default())
        }
        fn remove_file(&self, path: &Path) -> io::Result<()> {
            (self.hook)("remove", path)?;
            fs::remove_file(path)
        }
        fn remove_folder(&self, path: &Path) -> io::Result<()> {
            fs::remove_dir(path)
        }
        fn remove_link(&self, _path: &Path) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn recycle(&self, path: &Path) -> io::Result<()> {
            (self.hook)("recycle", path)?;
            if path.is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str, items: &[(&str, &str)]) -> Self {
            let dir = crate::testing::temp_root()
                .join(format!("ferrum-job-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            for sub in ["src", "dst"] {
                fs::create_dir_all(dir.join(sub)).unwrap();
            }
            for (path, text) in items {
                let path = dir.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            Self(dir)
        }
        fn at(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }
        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.at(path)).ok()
        }
        fn list(&self, path: &str) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.at(path))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
        fn steps(&self, operation: Operation, names: &[&str], renames: bool) -> Steps {
            let mut plan = Planner {
                enumerator: &StdEnumerator,
                same_volume: &|_, _| renames,
                cancel: &AtomicBool::new(false),
            }
            .plan(&Request {
                operation,
                folder: self.at("src"),
                names: names.iter().map(OsString::from).collect(),
                keep_paths: false,
                destination: Destination::Folder(self.at("dst")),
                links: Links::Keep,
                unpack: Unpack::No,
                into: None,
                only: None,
                new_names: false,
            })
            .unwrap();
            plan.decide_all(Choice::Overwrite);
            plan.steps(&StdEnumerator).unwrap()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn ops(hook: impl Fn(&str, &Path) -> io::Result<()> + Send + Sync + 'static) -> Ops {
        Ops {
            hook: Box::new(hook),
            lose: false,
            // To run all of these tests with several files at a time.
            at_once: std::env::var("FERRUM_AT_ONCE").map_or(1, |n| n.parse().unwrap()),
        }
    }

    /// Runs to the end, giving `answers` to the failures in turn.
    pub(crate) fn run_with(
        steps: Steps,
        ops: impl FileOps,
        verify: Verify,
        answers: &[Answer],
    ) -> Report {
        let job = Job::start(
            steps,
            Arc::new(ops),
            Options {
                verify,
                ..Options::default()
            },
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
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn run(steps: Steps, ops: Ops, answers: &[Answer]) -> Report {
        run_with(steps, ops, Verify::Contents, answers)
    }

    fn named(path: &Path, name: &str) -> bool {
        path.file_name() == Some(OsStr::new(name))
    }

    fn denied() -> io::Error {
        io::ErrorKind::PermissionDenied.into()
    }

    use Operation::{Copy, Move};

    #[test]
    fn system_errors_read_like_sentences() {
        let text = JobError::from(io::Error::from_raw_os_error(5)).to_string();
        assert!(!text.is_empty() && !text.contains("os error"), "{text}");
    }

    #[test]
    fn copies_and_moves_a_tree() {
        for (operation, renames) in [(Copy, false), (Move, false), (Move, true)] {
            let t = Temp::new("tree", &[("src/a/x.txt", "xx"), ("src/a/b/y.txt", "yyy")]);
            let steps = t.steps(operation, &["a"], renames);
            let expected = steps.totals;
            let report = run(steps, ops(|_, _| Ok(())), &[]);
            assert_eq!(report.done, expected);
            assert_eq!(t.read("dst/a/x.txt").as_deref(), Some("xx"));
            assert_eq!(t.read("dst/a/b/y.txt").as_deref(), Some("yyy"));
            assert_eq!(t.at("src/a").exists(), operation == Copy);
            assert_eq!(t.list("dst/a"), ["b", "x.txt"], "no temporary files");
            assert!(report.failed.is_empty() && report.kept.is_empty() && report.is_clean());
        }
    }

    /// Waits until `count` threads are here, or for a second.
    fn meet(here: &AtomicU64, count: u64) -> bool {
        here.fetch_add(1, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(1);
        while here.load(Ordering::SeqCst) < count && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        here.load(Ordering::SeqCst) >= count
    }

    /// In one test, as the seats belong to the whole program.
    #[test]
    fn several_files_at_a_time() {
        let names: Vec<String> = (0..12).map(|n| format!("src/a/d{n}/f{n}.txt")).collect();
        let files: Vec<_> = names.iter().map(|name| (&**name, &**name)).collect();
        for operation in [Copy, Move] {
            let t = Temp::new("several", &files);
            fs::create_dir(t.at("src/a/empty")).unwrap();
            let steps = t.steps(operation, &["a"], false);
            let expected = steps.totals;
            // Files in different folders are under way together.
            let (here, met) = (AtomicU64::new(0), Arc::new(AtomicBool::new(false)));
            let (seen, finished) = (met.clone(), Arc::new(Mutex::new(Vec::new())));
            let order = finished.clone();
            let mut several = ops(move |what, path| {
                if what == "copy" && !seen.load(Ordering::SeqCst) && meet(&here, 3) {
                    seen.store(true, Ordering::SeqCst);
                }
                if what == "copied" || what == "finish" {
                    order
                        .lock()
                        .unwrap()
                        .push((what.to_owned(), path.to_path_buf()));
                }
                Ok(())
            });
            several.at_once = 3;
            let report = run(steps, several, &[]);
            assert!(met.load(Ordering::SeqCst), "one after the other");
            assert!(report.is_clean(), "{}", report.details());
            assert_eq!(report.done, expected);
            for name in &names {
                assert_eq!(t.read(&name.replace("src", "dst")).as_ref(), Some(name));
            }
            assert_eq!(t.at("src/a").exists(), operation == Copy);
            // A folder gets its date after all that is in it.
            let finished = finished.lock().unwrap();
            for (at, (_, folder)) in finished.iter().enumerate().filter(|(_, e)| e.0 == "finish") {
                let late =
                    |(what, path): &(String, PathBuf)| what == "copied" && path.starts_with(folder);
                assert!(!finished[at..].iter().any(late), "{folder:?}");
            }
            assert_eq!(finished.iter().filter(|e| e.0 == "finish").count(), 14);
        }

        // One fails, is tried again and skipped; the others arrive.
        let t = Temp::new("several-fail", &files);
        let steps = t.steps(Move, &["a"], false);
        let mut faulty = ops(|what, path| match what {
            "halfway" if named(path, "f5.txt") => Err(denied()),
            _ => Ok(()),
        });
        faulty.at_once = 3;
        let report = run(steps, faulty, &[Answer::Retry, Answer::Skip]);
        assert_eq!((report.done.files, report.failed.len()), (11, 1));
        assert_eq!((report.not_run, report.cancelled), (0, false));
        assert_eq!(
            t.read("src/a/d5/f5.txt").as_deref(),
            Some("src/a/d5/f5.txt")
        );
        assert_eq!(t.list("src/a"), ["d5"]);
        assert!(t.list("dst/a/d5").is_empty(), "no temporary files");

        // Stopped: what is under way ends, and leaves nothing half done.
        let t = Temp::new("several-stop", &files);
        let steps = t.steps(Copy, &["a"], false);
        let count = steps.steps.len();
        let mut faulty = ops(|what, path| match what {
            "halfway" if named(path, "f1.txt") => Err(denied()),
            _ => Ok(()),
        });
        faulty.at_once = 3;
        let report = run(steps, faulty, &[Answer::Stop]);
        assert!(report.cancelled && report.not_run > 0 && report.not_run < count);
        assert_eq!(report.failed.len(), 1);
        assert!(report.leftovers.is_empty());
        for n in 0..12 {
            let folder = t.at(&format!("dst/a/d{n}"));
            for file in fs::read_dir(folder).into_iter().flatten().flatten() {
                assert_eq!(file.file_name(), *format!("f{n}.txt"));
            }
        }
    }

    #[test]
    fn names_of_one_file_stay_together_when_asked() {
        // (hard links wanted, linking works) -> files copied
        for (keep, works, copies) in [(true, true, 1), (true, false, 3), (false, true, 3)] {
            let t = Temp::new("twins", &[("src/twin1", "x")]);
            for name in ["src/twin2", "src/twin3"] {
                fs::hard_link(t.at("src/twin1"), t.at(name)).unwrap();
            }
            let count = Arc::new(AtomicU64::new(0));
            let counted = count.clone();
            let ops = ops(move |what, _| match what {
                "copy" => {
                    counted.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
                "link" if !works => Err(denied()),
                _ => Ok(()),
            });
            let options = Options {
                verify: Verify::Contents,
                keep: Keep {
                    hard_links: keep,
                    ..Keep::default()
                },
                ..Options::default()
            };
            let steps = t.steps(Move, &["twin1", "twin2", "twin3"], false);
            let job = Job::start(steps, Arc::new(ops), options, None, Arc::new(|| {})).unwrap();
            let report = loop {
                if let Some(report) = job.report() {
                    break report;
                }
                assert!(job.question().is_none());
                thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(count.load(Ordering::Relaxed), copies);
            assert_eq!(report.lost.len(), if works { 0 } else { 2 }, "{report:?}");
            assert_eq!(t.list("dst"), ["twin1", "twin2", "twin3"]);
            assert!(t.list("src").is_empty(), "{report:?}");
            fs::write(t.at("dst/twin1"), "changed").unwrap();
            let linked = t.read("dst/twin3").as_deref() == Some("changed");
            assert_eq!(linked, copies == 1);
        }
    }

    #[test]
    fn the_journal_lasts_as_long_as_the_job() {
        let t = Temp::new("journal", &[("src/a.txt", "a"), ("src/b.txt", "b")]);
        let record = Record {
            dir: t.at("jobs"),
            task: Copy.into(),
            from: t.at("src"),
            to: t.at("dst"),
        };
        let steps = t.steps(Copy, &["a.txt", "b.txt"], false);
        let failing = ops(|_, path| {
            if named(path, "b.txt") {
                Err(denied())
            } else {
                Ok(())
            }
        });
        let job = Job::start(
            steps,
            Arc::new(failing),
            Options::default(),
            Some(record.clone()),
            Arc::new(|| {}),
        )
        .unwrap();
        while job.question().is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(t.list("jobs").len(), 1);
        assert!(
            journal::interrupted(&record.dir).is_empty(),
            "still running"
        );
        job.answer(Answer::Skip);
        while job.report().is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(t.list("jobs").is_empty());
    }

    #[test]
    fn a_failed_copy_can_be_retried_or_skipped_and_never_costs_the_source() {
        let t = Temp::new(
            "retry",
            &[("src/a.txt", "a"), ("src/b.txt", "b"), ("dst/b.txt", "old")],
        );
        let steps = t.steps(Move, &["a.txt", "b.txt"], false);
        let tries = AtomicU64::new(0);
        let faulty = ops(move |op, path| {
            let full = op == "halfway"
                && (named(path, "b.txt") || tries.fetch_add(1, Ordering::Relaxed) == 0);
            if full {
                Err(io::ErrorKind::StorageFull.into())
            } else {
                Ok(())
            }
        });
        let report = run(steps, faulty, &[Answer::Retry, Answer::Skip]);
        assert_eq!(t.read("dst/a.txt").as_deref(), Some("a"));
        assert_eq!(t.read("src/a.txt"), None);
        assert_eq!(t.read("src/b.txt").as_deref(), Some("b"), "source kept");
        assert_eq!(t.read("dst/b.txt").as_deref(), Some("old"), "target intact");
        assert_eq!(t.list("dst"), ["a.txt", "b.txt"], "no temporary files");
        assert!(matches!(
            report.failed[0].error,
            JobError::Io(io::ErrorKind::StorageFull, _)
        ));
        assert_eq!(report.done.files, 1);
    }

    #[test]
    fn a_folder_that_cannot_be_made_keeps_its_source_even_when_empty() {
        let t = Temp::new("unmade", &[("src/a/in/f.txt", "f"), ("src/z.txt", "z")]);
        fs::create_dir(t.at("src/empty")).unwrap();
        let steps = t.steps(Move, &["a", "empty", "z.txt"], false);
        // Files with the wanted names appear after planning.
        fs::write(t.at("dst/a"), "in the way").unwrap();
        fs::write(t.at("dst/empty"), "in the way").unwrap();
        let report = run(steps, ops(|_, _| Ok(())), &[Answer::SkipAll]);
        assert_eq!(report.failed.len(), 2);
        assert_eq!(report.failed[0].error, JobError::TargetExists);
        assert!(t.at("src/empty").is_dir());
        assert_eq!(t.read("src/a/in/f.txt").as_deref(), Some("f"));
        assert_eq!(t.read("dst/a").as_deref(), Some("in the way"));
        assert_eq!(t.read("dst/z.txt").as_deref(), Some("z"));
        assert!(report.not_run > 0);
    }

    #[test]
    fn nothing_unapproved_is_replaced() {
        let t = Temp::new(
            "race",
            &[
                ("src/new.txt", "n"),
                ("src/old.txt", "o"),
                ("dst/old.txt", "1"),
            ],
        );
        for renames in [false, true] {
            let steps = t.steps(Move, &["new.txt", "old.txt"], renames);
            fs::write(t.at("dst/new.txt"), "appeared").unwrap();
            fs::write(t.at("dst/old.txt"), "edited since").unwrap();
            let report = run(steps, ops(|_, _| Ok(())), &[Answer::Skip, Answer::Skip]);
            let errors: Vec<_> = report.failed.iter().map(|f| f.error.clone()).collect();
            assert_eq!(errors, [JobError::TargetExists, JobError::TargetChanged]);
            assert_eq!(t.read("dst/new.txt").as_deref(), Some("appeared"));
            assert_eq!(t.read("dst/old.txt").as_deref(), Some("edited since"));
            assert_eq!(t.list("src"), ["new.txt", "old.txt"]);
            fs::remove_file(t.at("dst/new.txt")).unwrap();
            fs::write(t.at("dst/old.txt"), "1").unwrap();
        }
    }

    #[test]
    fn a_target_that_appears_during_the_copy_stays() {
        let t = Temp::new("late", &[("src/a.txt", "a")]);
        let steps = t.steps(Move, &["a.txt"], false);
        let target = t.at("dst/a.txt");
        let racing = ops(move |op, _| match op {
            "copied" => fs::write(&target, "late"),
            _ => Ok(()),
        });
        let report = run(steps, racing, &[Answer::Skip]);
        assert_eq!(report.failed[0].error, JobError::TargetExists);
        assert_eq!(t.read("dst/a.txt").as_deref(), Some("late"));
        assert_eq!(t.read("src/a.txt").as_deref(), Some("a"));
        assert_eq!(t.list("dst"), ["a.txt"]);
    }

    #[test]
    fn changed_or_missing_sources_are_noticed() {
        let t = Temp::new(
            "stale",
            &[("src/a.txt", "a"), ("src/b.txt", "b"), ("src/c.txt", "c")],
        );
        let steps = t.steps(Move, &["a.txt", "b.txt", "c.txt"], false);
        fs::write(t.at("src/a.txt"), "longer now").unwrap();
        fs::remove_file(t.at("src/b.txt")).unwrap();
        // c grows after its copy is in place, just before the source goes.
        let source = t.at("src/c.txt");
        let racing = ops(move |op, path| match op {
            "rename" if named(path, "c.txt") => fs::write(&source, "newer"),
            _ => Ok(()),
        });
        let report = run(steps, racing, &[Answer::Skip, Answer::Skip]);
        let errors: Vec<_> = report.failed.iter().map(|f| f.error.clone()).collect();
        assert_eq!(errors, [JobError::SourceChanged, JobError::SourceGone]);
        assert_eq!(report.kept, [(t.at("src/c.txt"), Kept::Changed)]);
        assert_eq!(t.read("src/c.txt").as_deref(), Some("newer"));
        assert_eq!(t.read("dst/c.txt").as_deref(), Some("c"));
    }

    #[test]
    fn verification_catches_a_bad_copy() {
        // Same size and time, other contents.
        let damage = |op: &str, path: &Path| {
            if op == "copied" {
                let time = fs::metadata(path)?.modified()?;
                fs::write(path, "bad!")?;
                File::options().write(true).open(path)?.set_modified(time)?;
            }
            Ok(())
        };
        let t = Temp::new("verify", &[("src/a.txt", "good")]);
        let report = run(
            t.steps(Move, &["a.txt"], false),
            ops(damage),
            &[Answer::Skip],
        );
        assert_eq!(
            report.failed[0].error,
            JobError::Verify("the contents differ")
        );
        assert_eq!(t.read("src/a.txt").as_deref(), Some("good"));
        assert!(t.list("dst").is_empty());

        let truncate = |op: &str, path: &Path| match op {
            "copied" => fs::write(path, "go"),
            _ => Ok(()),
        };
        let steps = t.steps(Move, &["a.txt"], false);
        let report = run_with(steps, ops(truncate), Verify::SizeAndTime, &[Answer::Skip]);
        assert_eq!(report.failed[0].error, JobError::Verify("the size differs"));
        assert_eq!(t.read("src/a.txt").as_deref(), Some("good"));
    }

    #[test]
    fn a_move_keeps_sources_it_cannot_remove_or_whose_data_would_be_lost() {
        let t = Temp::new("kept", &[("src/d/a.txt", "a")]);
        let locked = ops(|op, path| {
            if op == "remove" && named(path, "a.txt") {
                Err(denied())
            } else {
                Ok(())
            }
        });
        let report = run(t.steps(Move, &["d"], false), locked, &[]);
        assert_eq!(report.kept.len(), 2, "the file and its folder: {report:?}");
        assert_eq!(t.read("src/d/a.txt").as_deref(), Some("a"));
        assert_eq!(t.read("dst/d/a.txt").as_deref(), Some("a"));

        let mut lossy = ops(|_, _| Ok(()));
        lossy.lose = true;
        let report = run(t.steps(Move, &["d"], false), lossy, &[]);
        assert_eq!(report.kept[0].1, Kept::WouldLose(vec![":extra".into()]));
        assert!(!report.is_clean());
        let words = ["item", "items", "moved"];
        assert_eq!(report.summary(1, words), "1 item was moved.");
        assert_eq!(report.summary(3, words), "1 of 3 items was moved.");
        let text = report.details();
        assert!(text.contains("a.txt - the copy lacks :extra"), "{text}");
        assert_eq!(report.lost.len(), 1);
        assert_eq!(t.read("src/d/a.txt").as_deref(), Some("a"));
    }

    #[test]
    fn the_next_file_does_not_wait_for_the_disk() {
        let t = Temp::new("settle", &[("src/d/a.txt", "a"), ("src/d/b.txt", "b")]);
        let (began, begins) = mpsc::channel();
        let ends = Mutex::new((began, begins));
        let source = t.at("src/d/a.txt");
        // The disk takes the first file only once the second is being copied.
        let slow = ops(move |op, path| {
            if op == "copy" && named(path, "b.txt") {
                assert!(source.exists(), "removed before it was on the disk");
                ends.lock().unwrap().0.send(()).unwrap();
            } else if op == "flush" && named(path, "a.txt") {
                let deadline = Instant::now() + Duration::from_secs(10);
                while ends.lock().unwrap().1.try_recv().is_err() {
                    if Instant::now() > deadline {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(())
        });
        let report = run(t.steps(Move, &["d"], false), slow, &[]);
        assert!(report.is_clean(), "{}", report.details());
        assert_eq!(t.list("dst/d"), ["a.txt", "b.txt"]);
        assert!(t.list("src").is_empty(), "the emptied folder went, too");
    }

    #[test]
    fn a_move_keeps_the_original_when_the_disk_fails() {
        let t = Temp::new("unflushed", &[("src/a.txt", "a"), ("src/b.txt", "b")]);
        let failing = ops(|op, path| {
            if op == "flush" && named(path, "a.txt") {
                Err(denied())
            } else {
                Ok(())
            }
        });
        let report = run(t.steps(Move, &["a.txt", "b.txt"], false), failing, &[]);
        assert!(
            matches!(&report.kept[..], [(path, Kept::NotWritten(_))] if named(path, "a.txt")),
            "{report:?}"
        );
        assert_eq!(t.list("src"), ["a.txt"]);
        assert_eq!(t.list("dst"), ["a.txt", "b.txt"]);
    }

    #[test]
    fn a_paused_job_waits_and_can_be_stopped() {
        let t = Temp::new("pause", &[("src/a.txt", "a"), ("src/b.txt", "bc")]);
        for stop in [false, true] {
            let _ = std::fs::remove_dir_all(t.0.join("dst"));
            std::fs::create_dir(t.0.join("dst")).unwrap();
            let (reached, wait) = std::sync::mpsc::channel();
            let (go, gate) = std::sync::mpsc::channel::<()>();
            let ends = Mutex::new((reached, gate));
            let first = AtomicBool::new(true);
            let slow = ops(move |op, _| {
                if op == "copy" && first.swap(false, Ordering::Relaxed) {
                    let ends = ends.lock().unwrap();
                    ends.0.send(()).unwrap();
                    ends.1.recv().unwrap();
                }
                Ok(())
            });
            let steps = t.steps(Copy, &["a.txt", "b.txt"], false);
            assert_eq!(steps.totals.items(), 2);
            let quiet: Waker = Arc::new(|| {});
            let job = Job::start(steps, Arc::new(slow), Options::default(), None, quiet).unwrap();
            wait.recv().unwrap();
            job.pause(true);
            go.send(()).unwrap();
            thread::sleep(Duration::from_millis(50));
            assert!(job.paused() && job.report().is_none());
            assert_eq!(job.progress().items, 0);
            if stop {
                job.cancel();
            } else {
                job.pause(false);
            }
            let deadline = Instant::now() + Duration::from_secs(20);
            let report = loop {
                if let Some(report) = job.report() {
                    break report;
                }
                assert!(Instant::now() < deadline, "it never ends");
                thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(report.cancelled, stop);
            assert_eq!(t.list("dst").len(), if stop { 0 } else { 2 });
            assert_eq!(job.progress().items, if stop { 0 } else { 2 });
        }
    }

    #[test]
    fn cancelling_removes_the_partial_copy_and_ends_a_question() {
        let t = Temp::new("cancel", &[("src/a.txt", "a"), ("src/b.txt", "b")]);
        let (started, wait) = std::sync::mpsc::channel();
        let started = Mutex::new(started);
        let release = Arc::new(AtomicBool::new(false));
        let gate = release.clone();
        let slow = ops(move |op, _| {
            if op == "copy" {
                let _ = started.lock().unwrap().send(());
                while !gate.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(())
        });
        let finish = |job: &Job| {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(report) = job.report() {
                    return report;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
        };
        let start = |ops: Ops| {
            let steps = t.steps(Move, &["a.txt", "b.txt"], false);
            Job::start(
                steps,
                Arc::new(ops),
                Options::default(),
                None,
                Arc::new(|| {}),
            )
            .unwrap()
        };
        let job = start(slow);
        wait.recv().unwrap();
        job.cancel();
        release.store(true, Ordering::Relaxed);
        let report = finish(&job);
        assert!(report.cancelled);
        assert_eq!(report.not_run, 2);
        let words = ["item", "items", "moved"];
        assert_eq!(report.summary(2, words), "Stopped. Nothing was moved.");
        assert!(t.list("dst").is_empty(), "{:?}", t.list("dst"));
        assert_eq!(t.list("src"), ["a.txt", "b.txt"]);

        let job = start(ops(
            |op, _| if op == "copy" { Err(denied()) } else { Ok(()) },
        ));
        while job.question().is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        job.cancel();
        let report = finish(&job);
        assert!(report.cancelled && report.failed.len() == 1 && report.not_run == 1);
        assert_eq!(job.question(), None);

        // An error that comes with the stopping is not worth telling.
        let (started, wait) = std::sync::mpsc::channel();
        let started = Mutex::new(started);
        let release = Arc::new(AtomicBool::new(false));
        let gate = release.clone();
        let job = start(ops(move |op, _| {
            if op != "copied" {
                return Ok(());
            }
            let _ = started.lock().unwrap().send(());
            while !gate.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(1));
            }
            Err(denied())
        }));
        wait.recv().unwrap();
        job.cancel();
        release.store(true, Ordering::Relaxed);
        let report = finish(&job);
        assert!(report.cancelled && report.failed.is_empty());
        assert!(t.list("dst").is_empty(), "{:?}", t.list("dst"));
    }
}
