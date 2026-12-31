//! Copies one file from or to a server, and goes on where it was when the
//! connection is lost on the way.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::{self, ErrorKind, Read, SeekFrom};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use super::{Change, Client, Kind, Start};
use crate::remote::device::{Contents, Sink};

/// The pauses between two attempts, the first of which comes at once.
const PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(8);
const SLICE: Duration = Duration::from_millis(50);

/// What is done with a connection.
pub type Act<'a> = dyn FnMut(&mut Client) -> io::Result<()> + 'a;

/// Where connections come from, and how long to go on without one.
pub struct Line<'a> {
    /// Runs something with a signed-in connection.
    pub with: &'a dyn Fn(&mut Act) -> io::Result<()>,
    /// So long nothing may arrive until it is given up.
    pub patience: Duration,
    /// Gets `true` when the connection is lost, and `false` when it is back
    /// or given up.
    pub lost: &'a dyn Fn(bool),
}

impl fmt::Debug for Line<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Line")
            .field("patience", &self.patience)
            .finish_non_exhaustive()
    }
}

/// Whether `error` says that the connection is gone, and not more.
pub fn is_lost(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::ConnectionAborted | ErrorKind::NotConnected
    )
}

/// An error of this side, which another connection would not help with.
fn ours(error: io::Error) -> io::Error {
    match is_lost(&error) {
        true => io::Error::other(error.to_string()),
        false => error,
    }
}

impl Line<'_> {
    /// Runs `act` until it is done or fails for another reason. `at` tells
    /// how far it is; `idle` is asked during pauses whether to go on.
    fn persist(
        &self,
        at: &Cell<u64>,
        idle: &dyn Fn() -> io::Result<()>,
        act: &mut Act,
    ) -> io::Result<()> {
        let mut before = at.get();
        let mut since: Option<Instant> = None;
        let mut pause = Duration::ZERO;
        let result = loop {
            let error = match (self.with)(act) {
                Err(error) if is_lost(&error) => error,
                done => break done,
            };
            if at.get() != before {
                before = at.get();
                since = None;
                pause = Duration::ZERO;
            }
            let now = Instant::now();
            if now - *since.get_or_insert(now) >= self.patience {
                break Err(error);
            }
            (self.lost)(true);
            if let Err(stopped) = wait(pause, idle) {
                break Err(stopped);
            }
            pause = (pause * 2).clamp(PAUSE, LONGEST_PAUSE);
        };
        (self.lost)(false);
        result
    }

    /// Reads the file at `path` from byte `from` to its end. `each` also gets
    /// empty pieces, so that it can end this at any time.
    pub fn download(&self, path: &[u8], from: u64, each: &mut Sink) -> io::Result<()> {
        let at = Cell::new(from);
        let each = RefCell::new(each);
        let give = |piece: &[u8]| (each.borrow_mut())(piece).map_err(ours);
        let mut first = None;
        self.persist(&at, &|| give(&[]), &mut |client| {
            let there = client.stat(path)?.ok_or(ErrorKind::NotFound)?;
            match there.kind() {
                // Reading a pipe or a device might never end.
                Kind::Other => {
                    return Err(io::Error::other("This is a device or a pipe, not a file."));
                }
                Kind::Folder => return Err(ErrorKind::IsADirectory.into()),
                _ => {}
            }
            let now = (there.size, there.modified);
            if *first.get_or_insert(now) != now {
                return Err(io::Error::other(
                    "The file changed on the server while it was read.",
                ));
            }
            (self.lost)(false);
            client.read(path, at.get(), &mut |piece| {
                give(piece)?;
                at.set(at.get() + piece.len() as u64);
                Ok(())
            })
        })
    }

    /// Puts new contents into the file at `path`, which stays the same file: it
    /// keeps its owner, all rights and other names. When it fails, it may have
    /// only a part of them.
    pub fn rewrite(&self, path: &[u8], size: u64, from: &mut dyn Contents) -> io::Result<()> {
        self.upload(path, size, None, from, Some(0), None)
            .map_err(|(error, _)| error)
    }

    /// Makes the file at `path` of `size` bytes, or goes on with one that has
    /// the first `resume` bytes of it. When it fails what was written stays,
    /// and the number tells how much of it can be relied on. `permissions` are
    /// for a new file.
    pub fn upload(
        &self,
        path: &[u8],
        size: u64,
        modified: Option<SystemTime>,
        from: &mut dyn Contents,
        resume: Option<u64>,
        permissions: Option<u32>,
    ) -> Result<(), (io::Error, Option<u64>)> {
        let at = Cell::new(resume.unwrap_or(0));
        // Whether the file can only be ours.
        let mut tried = resume.is_some();
        let from = RefCell::new(from);
        let idle = || from.borrow_mut().read(&mut []).map(drop).map_err(ours);
        let result = self.persist(&at, &idle, &mut |client| {
            // A server that broke down may have less than it said.
            let there = match at.get() {
                0 => 0,
                _ => client.stat(path)?.and_then(|a| a.size).unwrap_or(0),
            };
            if there < at.get() {
                at.set(0);
            }
            let start = match at.get() {
                0 if tried => Start::Over,
                0 => Start::New,
                at => Start::At(at),
            };
            tried = true;
            let seek = from.borrow_mut().seek(SeekFrom::Start(at.get()));
            seek.map_err(ours)?;
            (self.lost)(false);
            let written = client.write(path, start, permissions, &mut Ours(&from));
            if let Some(sure) = client.written() {
                at.set(sure);
            } else if written.as_ref().is_err_and(|error| !is_lost(error)) {
                // Not even opened: what is there may be anyone's.
                tried = false;
            }
            if written? != size {
                return Err(io::Error::other("The file changed while it was copied."));
            }
            let Some(modified) = modified else {
                return Ok(());
            };
            let change = Change {
                modified: Some(modified),
                ..Change::default()
            };
            match client.change(path, &change) {
                Err(error) if is_lost(&error) => Err(error),
                // The caller sees by the date that it is another.
                _ => Ok(()),
            }
        });
        result.map_err(|error| (error, tried.then(|| at.get())))
    }
}

fn wait(pause: Duration, idle: &dyn Fn() -> io::Result<()>) -> io::Result<()> {
    let until = Instant::now() + pause;
    loop {
        idle()?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(SLICE));
    }
}

/// Reads for an upload, with errors that are known to be from this side.
struct Ours<'a, 'b>(&'a RefCell<&'b mut dyn Contents>);

impl Read for Ours<'_, '_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(buffer).map_err(ours)
    }
}
