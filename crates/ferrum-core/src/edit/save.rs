//! Writes a revision to the disk: to a new file beside the old one, which
//! takes its place when it is complete. Until then the old file is as it was.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::bytes::{IN_MEMORY, Source, Stamp};
use super::document::Content;

/// Written at once.
const PART: usize = 1024 * 1024;

/// What the frontend does with files.
#[derive(Debug, Clone, Copy)]
pub struct Files {
    /// Gives the first file the name of the second. One that is there is
    /// replaced and passes on what belongs to its name, such as permissions.
    pub replace: fn(&Path, &Path) -> io::Result<()>,
    /// How many names the file has.
    pub links: fn(&Path) -> u32,
}

/// How far it is, and whether it is still wanted.
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub cancel: AtomicBool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Another program changed the file.
    Changed,
    Cancelled,
    Failed(String),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::Interrupted => Failure::Cancelled,
            _ => Failure::Failed(error.to_string()),
        }
    }
}

/// A new file that is deleted unless it is used.
struct Temporary {
    path: PathBuf,
    keep: bool,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn create_beside(target: &Path) -> io::Result<(File, Temporary)> {
    let mut number = 0;
    loop {
        let mut name = target.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}-{number}.fn-new", std::process::id()));
        let path = target.with_file_name(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, Temporary { path, keep: false })),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && number < 100 => {
                number += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn write(content: &Content, file: &mut File, progress: &Progress) -> io::Result<()> {
    let mut buf = vec![0; PART];
    let mut at = 0;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = content.read_at(at, &mut buf)?;
        if n == 0 {
            return file.sync_all();
        }
        file.write_all(&buf[..n])?;
        at += n as u64;
        progress.done.store(at, Ordering::Relaxed);
    }
}

/// The content as it is read for a device, which gets it in one go.
pub(super) struct Reading<'a> {
    pub content: &'a Content,
    pub progress: &'a Progress,
    pub at: u64,
}

impl io::Read for Reading<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.progress.cancel.load(Ordering::Relaxed) {
            // Not `Interrupted`, on which reading would go on.
            return Err(io::Error::other("Stopped."));
        }
        let n = self.content.read_at(self.at, buf)?;
        self.at += n as u64;
        self.progress.done.store(self.at, Ordering::Relaxed);
        Ok(n)
    }
}

impl io::Seek for Reading<'_> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let (base, by) = match to {
            io::SeekFrom::Start(at) => (at, 0),
            io::SeekFrom::End(by) => (self.content.len(), by),
            io::SeekFrom::Current(by) => (self.at, by),
        };
        self.at = base
            .checked_add_signed(by)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// Saves to `target` and returns the state of the file afterwards. With
/// `expected` the file has to be in that state still. Can take long.
pub fn save(
    content: &Content,
    target: &Path,
    expected: Option<Stamp>,
    files: &Files,
    progress: &Progress,
) -> Result<Stamp, Failure> {
    // The file itself, where the path is a link to it.
    let target = match fs::canonicalize(target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => target.to_path_buf(),
        other => other?,
    };
    if fs::metadata(&target).is_ok_and(|data| data.permissions().readonly()) {
        return Err(Failure::Failed("the file is read-only".into()));
    }
    let changed = || {
        // One that is gone can be written again.
        let now = Stamp::of(&target).ok();
        expected.is_some() && now.is_some() && now != expected
    };
    if changed() {
        return Err(Failure::Changed);
    }
    let shared = (files.links)(&target) > 1;
    if shared && content.len() > IN_MEMORY {
        let why = "it has several names (hard links) and is too large to be changed in place";
        return Err(Failure::Failed(why.into()));
    }
    let (mut file, mut new) = create_beside(&target)?;
    write(content, &mut file, progress)?;
    drop(file);
    if changed() {
        return Err(Failure::Changed);
    }
    // Should this fail, the new file may be all there is.
    new.keep = true;
    let result = if shared {
        // A new file would have only one of the names.
        fs::copy(&new.path, &target).map(drop)
    } else {
        (files.replace)(&new.path, &target)
    };
    match result {
        Ok(()) => new.keep = false,
        Err(error) if !shared && target.exists() => {
            new.keep = false;
            return Err(Failure::Failed(error.to_string()));
        }
        Err(error) => {
            let kept = new.path.display();
            return Err(Failure::Failed(format!(
                "{error}. The content is in {kept}"
            )));
        }
    }
    Ok(Stamp::of(&target)?)
}
