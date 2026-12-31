//! Files that are edited in an archive: out of it into memory, and back by a
//! job that writes the archive anew.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use super::bytes::{Source, Stamp};
use super::document::Content;
use super::save::{Failure, Progress, write};
use crate::archive::Archives;
use crate::archive::pack::{self, Packing};
use crate::jobs::job::{Answer, FileOps, JobError, Options};
use crate::jobs::plan::{self, Step, Steps, Totals};
use crate::panel::loader::Enumerator;

/// What it takes to change an archive.
#[derive(Clone)]
pub struct Way {
    pub archives: Arc<Archives>,
    /// They know the archives, too.
    pub ops: Arc<dyn FileOps>,
    pub packing: Packing,
    /// For the file while it is packed.
    pub temp: PathBuf,
}

impl std::fmt::Debug for Way {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Way")
            .field("packing", &self.packing)
            .finish_non_exhaustive()
    }
}

/// The state of a file in an archive. `None` when it is not there.
pub fn stamp(archives: &Archives, path: &Path) -> io::Result<Option<Stamp>> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let entry = archives.stat(folder, name)?;
    Ok(entry.map(|entry| Stamp {
        len: entry.size(),
        modified: entry.modified(),
    }))
}

/// A folder of its own that goes with all that is in it.
struct Folder(PathBuf);

impl Folder {
    fn new(temp: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = temp.join(format!("fn-edit-{}-{number}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && number < 10_000 => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Puts a revision in the place of the file at `path` in an archive, as
/// [`super::save::save`] does for others.
pub fn save(
    content: &Content,
    path: &Path,
    expected: Option<Stamp>,
    way: &Way,
    progress: &Progress,
) -> Result<Stamp, Failure> {
    let now = stamp(&way.archives, path)?;
    if expected.is_some() && now.is_some() && now != expected {
        return Err(Failure::Changed);
    }
    let name = path.file_name().unwrap_or_default();
    let folder = Folder::new(&way.temp)?;
    let source = folder.0.join(name);
    write(content, &mut File::create_new(&source)?, progress)?;
    let entry = way.ops.stat(&folder.0, name)?;
    let entry = entry.ok_or(io::Error::from(io::ErrorKind::NotFound))?;
    let step = Step::CopyFile {
        source,
        target: path.to_path_buf(),
        stamp: plan::Stamp::of(&entry),
        replace: now.map(|now| plan::Stamp {
            size: now.len,
            modified: now.modified,
        }),
        remove_source: false,
    };
    let steps = Steps {
        steps: vec![step],
        totals: Totals {
            files: 1,
            bytes: content.len(),
            ..Totals::default()
        },
    };
    let packing = way.packing.clone();
    let ops = way.ops.clone();
    let job = pack::start(
        steps,
        ops,
        packing,
        Options::default(),
        None,
        Arc::new(|| {}),
    )?;
    let mut failed = None;
    let report = loop {
        if progress.cancel.load(Ordering::Relaxed) {
            job.cancel();
        }
        if let Some(failure) = job.question() {
            failed = Some(failure.error);
            job.answer(Answer::Stop);
        }
        if let Some(report) = job.report() {
            break report;
        }
        thread::sleep(Duration::from_millis(20));
    };
    match failed.or(report
        .failed
        .into_iter()
        .next()
        .map(|failure| failure.error))
    {
        Some(JobError::TargetChanged | JobError::TargetExists) => return Err(Failure::Changed),
        Some(error) => return Err(Failure::Failed(error.to_string())),
        None if report.done.files == 0 => return Err(Failure::Cancelled),
        None => {}
    }
    stamp(&way.archives, path)?.ok_or(Failure::Failed("it is not in the archive".into()))
}
