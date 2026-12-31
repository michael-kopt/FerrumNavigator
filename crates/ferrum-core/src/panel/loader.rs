//! Background directory enumeration and change watching.
//!
//! Each shown location has its own worker thread, so a stalled share cannot
//! delay another panel. The worker starts watching before it lists (so no
//! change is missed), streams entries in bounded batches through a bounded
//! queue, and then stays on to turn change notifications into updates:
//! notifications are coalesced, changed names are looked up one by one, and
//! an overflow or a large burst triggers a complete re-listing. Workers wake
//! the UI at most once until it drains the queue. A cancelled worker stops at
//! its next check; one stuck inside an OS call finishes later and its results
//! are dropped by request id.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::archive::{Inside, may_be_inside};
use crate::metrics;
use crate::panel::branch::{self, Listing, Lookup, Scan};
use crate::panel::entry::{Attributes, Entry, EntryKind};
use crate::panel::{RequestId, Update};
use crate::tuning::{self, ms};

/// Batches the queue holds before workers wait for the UI.
const QUEUE_DEPTH: usize = 64;
/// How often an idle watcher checks for cancellation.
const WATCH_POLL: Duration = Duration::from_millis(200);
/// More changed names than this are cheaper to apply as a re-listing.
const MAX_NAMES: usize = 512;

/// Lists a directory. Implementations call `sink` once per entry, excluding
/// `.` and `..`, and stop when it returns `Break`.
pub trait Enumerator: Send + Sync + 'static {
    fn enumerate(
        &self,
        dir: &Path,
        sink: &mut dyn FnMut(Entry) -> ControlFlow<()>,
    ) -> io::Result<()>;

    /// Looks up one entry. `Ok(None)` means it does not exist.
    fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>>;

    /// The archive that `dir` is, or is in.
    fn archive_of(&self, dir: &Path) -> Option<PathBuf> {
        let _ = dir;
        None
    }

    /// Reads the index of the archive that `dir` is or is in, so that all
    /// else about it is quick. `go_on` gets the percentage done from time to
    /// time, and stops it by returning `false`.
    fn prepare(&self, dir: &Path, go_on: &mut dyn FnMut(u8) -> bool) {
        let _ = (dir, go_on);
    }

    /// The checksum (CRC-32) of a file in an archive; `None` for ordinary
    /// files, which are read instead. This may have to unpack, so `go_on` is
    /// asked from time to time; when it returns `false` that is an error.
    fn checksum(&self, path: &Path, go_on: &dyn Fn() -> bool) -> io::Result<Option<u32>> {
        let _ = (path, go_on);
        Ok(None)
    }

    /// Set when `dir` is an archive or a folder in one.
    fn inside_archive(&self, dir: &Path) -> Option<Inside> {
        let _ = dir;
        None
    }
}

/// What a watcher reports about a directory.
#[derive(Debug)]
pub enum DirChange {
    /// These entries (direct children, by name) were added, removed, renamed
    /// or modified.
    Names(Vec<OsString>),
    /// Changes were lost (buffer overflow) or the watch failed: re-list.
    Rescan,
}

/// Stops watching when dropped.
pub trait WatchGuard: Send {}

/// Reports changes to a directory's direct children until the guard drops.
/// `notify` is called from a background thread.
pub trait Watcher: Send + Sync + 'static {
    fn watch(
        &self,
        dir: &Path,
        notify: Box<dyn Fn(DirChange) + Send + Sync>,
    ) -> io::Result<Box<dyn WatchGuard>>;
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
            if sink(entry_from(item.file_name(), &metadata)).is_break() {
                break;
            }
        }
        Ok(())
    }

    fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(metadata) => Ok(Some(entry_from(name.to_os_string(), &metadata))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn entry_from(name: OsString, metadata: &std::fs::Metadata) -> Entry {
    let kind = if metadata.is_dir() {
        EntryKind::Directory
    } else {
        EntryKind::File
    };
    let attributes = attributes_of(&name, metadata);
    let size = if metadata.is_dir() { 0 } else { metadata.len() };
    Entry::new(name, kind, size, metadata.modified().ok(), attributes)
}

/// Whether reading the file would fetch it, from a cloud drive or a linked
/// phone.
pub fn online_only(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE: u32 = 0x1000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_attributes() & (OFFLINE | RECALL_ON_DATA_ACCESS) != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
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
        archive: raw & 0x20 != 0,
    }
}

#[cfg(not(windows))]
fn attributes_of(name: &std::ffi::OsStr, metadata: &std::fs::Metadata) -> Attributes {
    Attributes {
        hidden: name.as_encoded_bytes().first() == Some(&b'.'),
        read_only: metadata.permissions().readonly(),
        system: false,
        reparse_point: metadata.file_type().is_symlink(),
        archive: false,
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
    /// Comes first for a location that may be in an archive, going by its
    /// name; `None` when it is not.
    Archive {
        side: Side,
        request: RequestId,
        inside: Option<Inside>,
    },
    Batch {
        side: Side,
        request: RequestId,
        entries: Vec<Entry>,
    },
    Done {
        side: Side,
        request: RequestId,
        error: Option<String>,
        /// For a branch view.
        scan: Option<Scan>,
    },
    /// Changes after the listing completed.
    Update {
        side: Side,
        request: RequestId,
        update: Update,
    },
    /// The location can no longer be listed (deleted, disconnected).
    Lost {
        side: Side,
        request: RequestId,
        error: String,
    },
}

/// Called from a worker thread when results are waiting. The Windows
/// frontend posts a message to the UI thread.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Loader {
    enumerator: Arc<dyn Enumerator>,
    watcher: Option<Arc<dyn Watcher>>,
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
    /// Without a watcher, locations are listed once and only reload on request.
    pub fn new(
        enumerator: Arc<dyn Enumerator>,
        watcher: Option<Arc<dyn Watcher>>,
        waker: Waker,
    ) -> Self {
        let (sender, receiver) = sync_channel(QUEUE_DEPTH);
        Self {
            enumerator,
            watcher,
            sender,
            receiver,
            waker,
            pending: Arc::new(AtomicBool::new(false)),
            cancel: [Mutex::new(None), Mutex::new(None)],
        }
    }

    /// Starts listing and watching `path` for `side`, cancelling that side's
    /// previous worker. With `listing` it lists that instead, without
    /// watching: a whole tree changes too often.
    pub fn start(&self, side: Side, request: RequestId, path: PathBuf, listing: Option<Listing>) {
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
        let watcher = self.watcher.clone();
        let spawned = thread::Builder::new()
            .name(format!("load-{side:?}-{request}"))
            .spawn(move || {
                // An archive is not watched: Windows watches folders only.
                let is_archive = worker.report_archive(&*enumerator, &path);
                if worker.cancelled() {
                    return;
                }
                let watcher = watcher.filter(|_| !is_archive);
                match listing {
                    Some(listing) => worker.run_listing(&*enumerator, &path, &listing),
                    None => worker.run(&*enumerator, watcher.as_deref(), &path),
                }
            });

        if let Err(error) = spawned {
            // Report through the normal path so the panel leaves "loading".
            let _ = self.sender.try_send(LoadEvent::Done {
                side,
                request,
                error: Some(format!("could not start worker: {error}")),
                scan: None,
            });
            (self.waker)();
        }
    }

    /// Stops that side's worker. What it already sent may still arrive.
    pub fn stop(&self, side: Side) {
        if let Some(cancel) = &*self.cancel[side.index()]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Looks `paths` below `root` up again, on a thread, and reports them as
    /// an update of `request`: how a branch view follows a finished job.
    /// Folders are left alone unless the view has some.
    pub fn recheck(
        &self,
        side: Side,
        request: RequestId,
        root: PathBuf,
        paths: Vec<PathBuf>,
        with_folders: bool,
        focus: Option<OsString>,
    ) {
        let worker = Worker {
            side,
            request,
            cancel: Arc::default(),
            sender: self.sender.clone(),
            waker: self.waker.clone(),
            pending: self.pending.clone(),
        };
        let enumerator = self.enumerator.clone();
        // Without the thread the view stays as it is until refreshed.
        let _ = thread::Builder::new()
            .name(format!("recheck-{side:?}-{request}"))
            .spawn(move || {
                let mut update = Update {
                    focus,
                    ..Update::default()
                };
                let mut lookup = Lookup {
                    enumerator: &*enumerator,
                    root: &root,
                    folder: None,
                };
                for path in paths {
                    match lookup.get(&path) {
                        Ok(Some(entry)) if entry.is_dir() && !with_folders => {}
                        Ok(Some(entry)) => update.upserts.push(entry),
                        Ok(None) => update.removes.push(path.into_os_string()),
                        Err(_) => {}
                    }
                }
                worker.send(LoadEvent::Update {
                    side,
                    request,
                    update,
                });
            });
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

    fn report_archive(&self, enumerator: &dyn Enumerator, path: &Path) -> bool {
        if !may_be_inside(path) {
            return false;
        }
        let mut shown = Instant::now();
        enumerator.prepare(path, &mut |percent| {
            if shown.elapsed() >= ms(tuning::numbers().archive_progress_ms) {
                shown = Instant::now();
                self.send(LoadEvent::Archive {
                    side: self.side,
                    request: self.request,
                    inside: Some(Inside {
                        note: None,
                        reading: Some(percent),
                    }),
                });
            }
            !self.cancelled()
        });
        if self.cancelled() {
            // Nobody waits for what it is, and finding out may take long.
            return true;
        }
        let inside = enumerator.inside_archive(path);
        let is_archive = inside.is_some();
        self.send(LoadEvent::Archive {
            side: self.side,
            request: self.request,
            inside,
        });
        is_archive
    }

    fn run(&self, enumerator: &dyn Enumerator, watcher: Option<&dyn Watcher>, path: &Path) {
        // Watch first, so changes made while listing are not missed.
        let (changes_tx, changes) = channel();
        let guard = watcher.and_then(|watcher| {
            let notify = Box::new(move |change| {
                let _ = changes_tx.send(change);
            });
            watcher
                .watch(path, notify)
                .map_err(|error| {
                    metrics::log(format_args!("watch {}: {error}", path.display()));
                })
                .ok()
        });

        let listed = self.list(enumerator, path);
        if listed && let Some(_guard) = guard {
            self.watch_loop(enumerator, path, &changes);
        }
    }

    /// Streams the listing. Returns whether it succeeded.
    fn list(&self, enumerator: &dyn Enumerator, path: &Path) -> bool {
        self.stream(|sink| enumerator.enumerate(path, sink).map(|()| None))
    }

    fn run_listing(&self, enumerator: &dyn Enumerator, path: &Path, listing: &Listing) {
        self.stream(|sink| match listing {
            Listing::Tree(options) => branch::walk(enumerator, path, options, sink).map(Some),
            Listing::Found(found) => Ok(Some(branch::list_found(enumerator, found, sink))),
        });
    }

    /// Sends what `produce` lists in batches, then how it ended.
    fn stream(
        &self,
        produce: impl FnOnce(&mut dyn FnMut(Entry) -> ControlFlow<()>) -> io::Result<Option<Scan>>,
    ) -> bool {
        let numbers = tuning::numbers();
        let flush_after = ms(numbers.rows_ms);
        let mut limit = numbers.first_rows as usize;
        let mut batch = Vec::with_capacity(limit);
        let mut last_flush = Instant::now();

        let result = produce(&mut |entry| {
            if self.cancelled() {
                return ControlFlow::Break(());
            }
            batch.push(entry);
            if batch.len() >= limit || last_flush.elapsed() >= flush_after {
                self.send(LoadEvent::Batch {
                    side: self.side,
                    request: self.request,
                    entries: std::mem::take(&mut batch),
                });
                limit = numbers.more_rows as usize;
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
        let (error, scan) = match result {
            Ok(scan) => (None, scan),
            Err(error) => (Some(error.to_string()), None),
        };
        let succeeded = error.is_none();
        self.send(LoadEvent::Done {
            side: self.side,
            request: self.request,
            error,
            scan,
        });
        succeeded
    }

    /// Turns change notifications into updates until cancelled or until the
    /// watch ends.
    fn watch_loop(&self, enumerator: &dyn Enumerator, path: &Path, changes: &Receiver<DirChange>) {
        loop {
            if self.cancelled() {
                return;
            }
            let first = match changes.recv_timeout(WATCH_POLL) {
                Ok(change) => change,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            };

            // Coalesce a burst: wait for a quiet gap, but never hold longer
            // than `watch_most_ms`.
            let held_since = Instant::now();
            let mut names = HashSet::new();
            let mut rescan = false;
            let mut absorb = |change| match change {
                DirChange::Names(list) => names.extend(list),
                DirChange::Rescan => rescan = true,
            };
            absorb(first);
            while held_since.elapsed() < ms(tuning::numbers().watch_most_ms) {
                match changes.recv_timeout(ms(tuning::numbers().watch_quiet_ms)) {
                    Ok(change) => absorb(change),
                    Err(_) => break,
                }
            }
            if self.cancelled() {
                return;
            }

            if rescan || names.len() > MAX_NAMES {
                let mut upserts = Vec::new();
                let result = enumerator.enumerate(path, &mut |entry| {
                    if self.cancelled() {
                        return ControlFlow::Break(());
                    }
                    upserts.push(entry);
                    ControlFlow::Continue(())
                });
                match result {
                    Ok(()) => self.send(LoadEvent::Update {
                        side: self.side,
                        request: self.request,
                        update: Update {
                            full: true,
                            upserts,
                            ..Update::default()
                        },
                    }),
                    Err(error) => {
                        self.send(LoadEvent::Lost {
                            side: self.side,
                            request: self.request,
                            error: error.to_string(),
                        });
                        return;
                    }
                }
            } else {
                let mut update = Update::default();
                for name in names {
                    match enumerator.stat(path, &name) {
                        Ok(Some(entry)) => update.upserts.push(entry),
                        Ok(None) => update.removes.push(name),
                        // Unreadable right now (locked, in use): keep what we have.
                        Err(_) => {}
                    }
                }
                if !update.upserts.is_empty() || !update.removes.is_empty() {
                    self.send(LoadEvent::Update {
                        side: self.side,
                        request: self.request,
                        update,
                    });
                }
            }
        }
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

    /// A path under the test folder that does not exist; nothing is created.
    fn absent_dir(name: &str) -> PathBuf {
        crate::testing::temp_root().join(format!(
            "ferrum-loader-absent-{name}-{}",
            std::process::id()
        ))
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = crate::testing::temp_root()
            .join(format!("ferrum-loader-{name}-{}", std::process::id()));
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
            None,
            Arc::new(move || waker_signal.wake()),
        );
        loader.start(Side::Left, 1, dir.clone(), None);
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
            None,
            Arc::new(move || waker_signal.wake()),
        );
        loader.start(Side::Right, 1, absent_dir("missing"), None);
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

        fn stat(&self, _dir: &Path, _name: &OsStr) -> io::Result<Option<Entry>> {
            Ok(None)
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

        fn stat(&self, dir: &Path, name: &OsStr) -> io::Result<Option<Entry>> {
            StdEnumerator.stat(dir, name)
        }
    }

    #[test]
    fn a_stalled_location_does_not_block_the_other_panel() {
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let signal = Arc::new(Signal::default());
        let waker_signal = signal.clone();
        let loader = Loader::new(
            Arc::new(Mixed(Stalled(release.clone()))),
            None,
            Arc::new(move || waker_signal.wake()),
        );
        let dir = temp_dir("local");
        std::fs::write(dir.join("a.txt"), b"x").unwrap();

        loader.start(Side::Left, 1, PathBuf::from("stall"), None);
        loader.start(Side::Right, 1, dir.clone(), None);
        let (count, error) = collect_until_done(&loader, &signal, Side::Right);
        assert_eq!((count, error), (1, None));

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        std::fs::remove_dir_all(dir).unwrap();
    }

    type Notify = Box<dyn Fn(DirChange) + Send + Sync>;

    /// A watcher the test triggers by hand. It keeps the latest callback and
    /// counts guards that are still alive.
    #[derive(Default, Clone)]
    struct FakeWatcher {
        latest: Arc<Mutex<Option<Notify>>>,
        live: Arc<std::sync::atomic::AtomicUsize>,
    }

    struct FakeGuard(Arc<std::sync::atomic::AtomicUsize>);

    impl WatchGuard for FakeGuard {}

    impl Drop for FakeGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Watcher for FakeWatcher {
        fn watch(&self, _dir: &Path, notify: Notify) -> io::Result<Box<dyn WatchGuard>> {
            *self.latest.lock().unwrap() = Some(notify);
            self.live.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeGuard(self.live.clone())))
        }
    }

    impl FakeWatcher {
        fn fire(&self, change: DirChange) {
            (self.latest.lock().unwrap().as_ref().expect("watching"))(change);
        }

        fn live(&self) -> usize {
            self.live.load(Ordering::SeqCst)
        }
    }

    /// Waits for the next Update or Lost event for `side`.
    fn next_change(loader: &Loader, signal: &Signal) -> LoadEvent {
        loop {
            signal.wait();
            if let Some(event) = loader
                .drain()
                .into_iter()
                .find(|e| matches!(e, LoadEvent::Update { .. } | LoadEvent::Lost { .. }))
            {
                return event;
            }
        }
    }

    fn watched_loader() -> (Loader, Arc<Signal>, FakeWatcher) {
        let signal = Arc::new(Signal::default());
        let waker_signal = signal.clone();
        let watcher = FakeWatcher::default();
        let loader = Loader::new(
            Arc::new(StdEnumerator),
            Some(Arc::new(watcher.clone())),
            Arc::new(move || waker_signal.wake()),
        );
        (loader, signal, watcher)
    }

    #[test]
    fn changed_names_become_upserts_and_removes() {
        let dir = temp_dir("watch-names");
        std::fs::write(dir.join("old.txt"), b"x").unwrap();
        let (loader, signal, watcher) = watched_loader();
        loader.start(Side::Left, 7, dir.clone(), None);
        collect_until_done(&loader, &signal, Side::Left);

        std::fs::remove_file(dir.join("old.txt")).unwrap();
        std::fs::write(dir.join("new.txt"), b"12345").unwrap();
        watcher.fire(DirChange::Names(vec!["old.txt".into()]));
        watcher.fire(DirChange::Names(vec!["new.txt".into(), "old.txt".into()]));

        let LoadEvent::Update {
            request, update, ..
        } = next_change(&loader, &signal)
        else {
            panic!("expected an update");
        };
        assert_eq!(request, 7);
        assert!(!update.full);
        assert_eq!(update.removes, [OsString::from("old.txt")]);
        assert_eq!(update.upserts.len(), 1, "coalesced into one update");
        assert_eq!(update.upserts[0].name(), "new.txt");
        assert_eq!(update.upserts[0].size(), 5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overflow_triggers_a_full_listing() {
        let dir = temp_dir("watch-rescan");
        std::fs::write(dir.join("a"), b"").unwrap();
        let (loader, signal, watcher) = watched_loader();
        loader.start(Side::Left, 1, dir.clone(), None);
        collect_until_done(&loader, &signal, Side::Left);

        std::fs::write(dir.join("b"), b"").unwrap();
        watcher.fire(DirChange::Rescan);
        let LoadEvent::Update { update, .. } = next_change(&loader, &signal) else {
            panic!("expected an update");
        };
        assert!(update.full);
        assert_eq!(update.upserts.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_deleted_location_is_reported_lost() {
        let dir = temp_dir("watch-lost");
        let (loader, signal, watcher) = watched_loader();
        loader.start(Side::Right, 1, dir.clone(), None);
        collect_until_done(&loader, &signal, Side::Right);

        std::fs::remove_dir_all(&dir).unwrap();
        watcher.fire(DirChange::Rescan);
        assert!(matches!(
            next_change(&loader, &signal),
            LoadEvent::Lost {
                side: Side::Right,
                ..
            }
        ));
    }

    #[test]
    fn navigating_away_stops_the_previous_watch() {
        let first = temp_dir("watch-stop-1");
        let second = temp_dir("watch-stop-2");
        let (loader, signal, watcher) = watched_loader();
        loader.start(Side::Left, 1, first.clone(), None);
        collect_until_done(&loader, &signal, Side::Left);
        assert_eq!(watcher.live(), 1);

        loader.start(Side::Left, 2, second.clone(), None);
        collect_until_done(&loader, &signal, Side::Left);
        // The old worker drops its watch at its next cancellation check.
        let deadline = Instant::now() + Duration::from_secs(5);
        while watcher.live() > 1 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(watcher.live(), 1, "only the current location is watched");
        std::fs::remove_dir_all(first).unwrap();
        std::fs::remove_dir_all(second).unwrap();
    }

    #[test]
    fn a_failed_listing_does_not_keep_watching() {
        let (loader, signal, watcher) = watched_loader();
        loader.start(Side::Left, 1, absent_dir("watch-fail"), None);
        let (_, error) = collect_until_done(&loader, &signal, Side::Left);
        assert!(error.is_some());
        let deadline = Instant::now() + Duration::from_secs(5);
        while watcher.live() > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(watcher.live(), 0);
    }
}
