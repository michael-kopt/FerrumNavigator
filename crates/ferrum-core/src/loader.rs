//! Background directory enumeration.
//!
//! Each load runs on its own worker thread so a stalled share cannot delay
//! another panel. Workers stream entries in bounded batches through a bounded
//! queue and wake the UI at most once until it drains the queue. Cancelled
//! workers stop at the next entry; a worker stuck inside an OS call simply
//! finishes later and its results are dropped by request id.

use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::entry::{Attributes, Entry, EntryKind};
use crate::panel::RequestId;

/// Entries in the first batch: small, so the first rows appear quickly.
const FIRST_BATCH: usize = 256;
/// Entries in later batches.
const BATCH: usize = 4096;
/// A partial batch is sent after this long, so slow locations show progress.
const FLUSH_AFTER: Duration = Duration::from_millis(50);
/// Batches the queue holds before workers wait for the UI.
const QUEUE_DEPTH: usize = 64;

/// Lists a directory. Implementations call `sink` once per entry, excluding
/// `.` and `..`, and stop when it returns `Break`.
pub trait Enumerator: Send + Sync + 'static {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()>;
}

/// Portable enumerator based on `std::fs::read_dir`.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdEnumerator;

impl Enumerator for StdEnumerator {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()> {
        for item in std::fs::read_dir(dir)? {
            let item = item?;
            let Ok(metadata) = item.metadata() else {
                continue;
            };
            let name = item.file_name();
            let kind = if metadata.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            let attributes = attributes_of(&name, &metadata);
            let size = if metadata.is_dir() { 0 } else { metadata.len() };
            let entry = Entry::new(name, kind, size, metadata.modified().ok(), attributes);
            if sink(entry).is_break() {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn attributes_of(_name: &std::ffi::OsStr, metadata: &std::fs::Metadata) -> Attributes {
    use std::os::windows::fs::MetadataExt;
    let raw = metadata.file_attributes();
    Attributes {
        read_only: raw & 0x1 != 0,
        hidden: raw & 0x2 != 0,
        system: raw & 0x4 != 0,
        reparse_point: raw & 0x400 != 0,
    }
}

#[cfg(not(windows))]
fn attributes_of(name: &std::ffi::OsStr, metadata: &std::fs::Metadata) -> Attributes {
    Attributes {
        hidden: name.as_encoded_bytes().first() == Some(&b'.'),
        read_only: metadata.permissions().readonly(),
        system: false,
        reparse_point: metadata.file_type().is_symlink(),
    }
}

/// Which panel a result belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn index(self) -> usize {
        match self {
            Side::Left => 0,
            Side::Right => 1,
        }
    }

    pub fn other(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        }
    }
}

#[derive(Debug)]
pub enum LoadEvent {
    Batch {
        side: Side,
        request: RequestId,
        entries: Vec<Entry>,
    },
    Done {
        side: Side,
        request: RequestId,
        error: Option<String>,
    },
}

/// Called from a worker thread when results are waiting. The Windows
/// frontend posts a message to the UI thread.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Loader {
    enumerator: Arc<dyn Enumerator>,
    sender: SyncSender<LoadEvent>,
    receiver: Receiver<LoadEvent>,
    waker: Waker,
    pending: Arc<AtomicBool>,
    cancel: [Mutex<Option<Arc<AtomicBool>>>; 2],
}

impl std::fmt::Debug for Loader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loader").finish_non_exhaustive()
    }
}

impl Loader {
    pub fn new(enumerator: Arc<dyn Enumerator>, waker: Waker) -> Self {
        let (sender, receiver) = sync_channel(QUEUE_DEPTH);
        Self {
            enumerator,
            sender,
            receiver,
            waker,
            pending: Arc::new(AtomicBool::new(false)),
            cancel: [Mutex::new(None), Mutex::new(None)],
        }
    }

    /// Starts enumerating `path` for `side`, cancelling that side's previous
    /// load.
    pub fn start(&self, side: Side, request: RequestId, path: PathBuf) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(previous) = self.cancel[side.index()]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(cancel.clone())
        {
            previous.store(true, Ordering::Relaxed);
        }

        let worker = Worker {
            side,
            request,
            cancel,
            sender: self.sender.clone(),
            waker: self.waker.clone(),
            pending: self.pending.clone(),
        };
        let enumerator = self.enumerator.clone();
        let spawned = thread::Builder::new()
            .name(format!("load-{side:?}-{request}"))
            .spawn(move || worker.run(&*enumerator, &path));
        if let Err(error) = spawned {
            // Report through the normal path so the panel leaves "loading".
            let _ = self.sender.try_send(LoadEvent::Done {
                side,
                request,
                error: Some(format!("could not start worker: {error}")),
            });
            (self.waker)();
        }
    }

    /// Takes every waiting event. Call when woken; clears the wake flag first
    /// so a worker that sends during the drain wakes the UI again.
    pub fn drain(&self) -> Vec<LoadEvent> {
        self.pending.store(false, Ordering::SeqCst);
        let mut events = Vec::new();
        while let Ok(event) = self.receiver.try_recv() {
            events.push(event);
        }
        events
    }
}

struct Worker {
    side: Side,
    request: RequestId,
    cancel: Arc<AtomicBool>,
    sender: SyncSender<LoadEvent>,
    waker: Waker,
    pending: Arc<AtomicBool>,
}

impl Worker {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn send(&self, event: LoadEvent) {
        if self.cancelled() || self.sender.send(event).is_err() {
            return;
        }
        if !self.pending.swap(true, Ordering::SeqCst) {
            (self.waker)();
        }
    }

    fn run(&self, enumerator: &dyn Enumerator, path: &Path) {
        let mut batch = Vec::with_capacity(FIRST_BATCH);
        let mut limit = FIRST_BATCH;
        let mut last_flush = Instant::now();

        let result = enumerator.enumerate(path, &mut |entry| {
            if self.cancelled() {
                return ControlFlow::Break(());
            }
            batch.push(entry);
            if batch.len() >= limit || last_flush.elapsed() >= FLUSH_AFTER {
                self.send(LoadEvent::Batch {
                    side: self.side,
                    request: self.request,
                    entries: std::mem::replace(&mut batch, Vec::with_capacity(BATCH)),
                });
                limit = BATCH;
                last_flush = Instant::now();
            }
            ControlFlow::Continue(())
        });

        if !batch.is_empty() {
            self.send(LoadEvent::Batch {
                side: self.side,
                request: self.request,
                entries: batch,
            });
        }
        self.send(LoadEvent::Done {
            side: self.side,
            request: self.request,
            error: result.err().map(|e| e.to_string()),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;

    /// Wakes a test thread waiting for results.
    #[derive(Default)]
    struct Signal {
        woken: Mutex<bool>,
        condvar: Condvar,
    }

    impl Signal {
        fn wake(&self) {
            *self.woken.lock().unwrap() = true;
            self.condvar.notify_all();
        }

        fn wait(&self) {
            let guard = self.woken.lock().unwrap();
            let (mut guard, timeout) = self
                .condvar
                .wait_timeout_while(guard, Duration::from_secs(10), |woken| !*woken)
                .unwrap();
            assert!(!timeout.timed_out(), "no results within 10 s");
            *guard = false;
        }
    }

    fn collect_until_done(loader: &Loader, signal: &Signal, side: Side) -> (usize, Option<String>) {
        let mut count = 0;
        loop {
            signal.wait();
            for event in loader.drain() {
                match event {
                    LoadEvent::Batch {
                        side: s, entries, ..
                    } if s == side => count += entries.len(),
                    LoadEvent::Done { side: s, error, .. } if s == side => return (count, error),
                    _ => {}
                }
            }
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ferrum-loader-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn streams_every_entry_of_a_real_directory() {
        let dir = temp_dir("stream");
        for i in 0..1000 {
            std::fs::write(dir.join(format!("f{i:04}.txt")), b"x").unwrap();
        }
        std::fs::create_dir(dir.join("sub")).unwrap();

        let signal = Arc::new(Signal::default());
        let waker_signal = signal.clone();
        let loader = Loader::new(
            Arc::new(StdEnumerator),
            Arc::new(move || waker_signal.wake()),
        );
        loader.start(Side::Left, 1, dir.clone());
        let (count, error) = collect_until_done(&loader, &signal, Side::Left);
        assert_eq!(count, 1001);
        assert_eq!(error, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_directory_reports_an_error() {
        let signal = Arc::new(Signal::default());
        let waker_signal = signal.clone();
        let loader = Loader::new(
            Arc::new(StdEnumerator),
            Arc::new(move || waker_signal.wake()),
        );
        loader.start(Side::Right, 1, temp_dir("missing").join("nope"));
        let (count, error) = collect_until_done(&loader, &signal, Side::Right);
        assert_eq!(count, 0);
        assert!(error.is_some());
    }

    /// An enumerator that blocks until released, like a stalled share.
    struct Stalled(Arc<(Mutex<bool>, Condvar)>);

    impl Enumerator for Stalled {
        fn enumerate(
            &self,
            _dir: &Path,
            _sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            let (lock, condvar) = &*self.0;
            let _released = condvar
                .wait_while(lock.lock().unwrap(), |released| !*released)
                .unwrap();
            Ok(())
        }
    }

    /// Routes by path: "stall" blocks, anything else uses the real file system.
    struct Mixed(Stalled);

    impl Enumerator for Mixed {
        fn enumerate(
            &self,
            dir: &Path,
            sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
        ) -> io::Result<()> {
            if dir.ends_with("stall") {
                self.0.enumerate(dir, sink)
            } else {
                StdEnumerator.enumerate(dir, sink)
            }
        }
    }

    #[test]
    fn a_stalled_location_does_not_block_the_other_panel() {
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::new(Signal::default());
        let waker_signal = signal.clone();
        let loader = Loader::new(
            Arc::new(Mixed(Stalled(release.clone()))),
            Arc::new(move || waker_signal.wake()),
        );
        let dir = temp_dir("local");
        std::fs::write(dir.join("a.txt"), b"x").unwrap();

        loader.start(Side::Left, 1, PathBuf::from("stall"));
        loader.start(Side::Right, 1, dir.clone());
        let (count, error) = collect_until_done(&loader, &signal, Side::Right);
        assert_eq!((count, error), (1, None));

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
