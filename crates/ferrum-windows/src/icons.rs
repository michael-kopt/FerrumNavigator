//! Shell icons and overlays.
//!
//! Every `SHGetFileInfoW` call runs on one background thread with its own STA
//! COM apartment: icon handlers and overlay handlers (cloud sync clients, for
//! example) can load DLLs, touch the network or hang. The UI thread asks for
//! the rows it paints and shows a placeholder until the answer arrives: the
//! icon last seen for the same extension, or the generic file or folder icon.
//!
//! Requests are served newest first, so the rows on screen win over rows that
//! were scrolled past; the queue is bounded and drops the oldest requests.
//!
//! Thread contract: `IconWorker` and `IconCache` live on the UI thread. The
//! worker thread owns its COM apartment and talks back only through the
//! shared result list and `WM_APP_ICONS`.
//!
//! Known limits: the system image list is sized for the system DPI, not per
//! monitor; paths of `MAX_PATH` or more get their extension's icon, because
//! the shell call does not accept long paths.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::SystemTime;

use ferrum_core::{Row, Side};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_OVERLAYINDEX, SHGFI_SMALLICON, SHGFI_SYSICONINDEX,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, PostMessageW, WM_APP};
use windows::core::PCWSTR;

/// Posted to the main window when icon results are waiting.
pub const WM_APP_ICONS: u32 = WM_APP + 3;

/// Requests waiting beyond this are dropped, oldest first.
const QUEUE_LIMIT: usize = 1024;
/// A side's cache is cleared when it grows past this.
const CACHE_LIMIT: usize = 200_000;

/// Extensions whose files carry their own icon, so the extension says nothing
/// about the icon of another file.
const OWN_ICON: [&str; 12] = [
    "exe",
    "lnk",
    "ico",
    "url",
    "cur",
    "ani",
    "scr",
    "cpl",
    "msc",
    "appref-ms",
    "website",
    "pif",
];

/// A system image list index and an overlay number (0 for none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Icon {
    pub index: i32,
    pub overlay: u8,
}

/// An entry is looked up again when its modification time changes.
type Key = (String, Option<SystemTime>);

struct Request {
    side: Side,
    generation: u64,
    key: Key,
    path: PathBuf,
    directory: bool,
    /// Set when files of this type share one icon.
    shared_ext: Option<String>,
}

enum Event {
    /// The system image list and the generic indices.
    Ready { list: isize, folder: i32, file: i32 },
    /// `icon` is `None` when the request was dropped or the lookup failed.
    Icon {
        side: Side,
        generation: u64,
        key: Key,
        shared_ext: Option<String>,
        icon: Option<Icon>,
    },
}

struct Shared {
    queue: Mutex<VecDeque<Request>>,
    wake: Condvar,
    events: Mutex<Vec<Event>>,
    posted: AtomicBool,
    stop: AtomicBool,
    /// The main window, as a raw value because HWND is not Send.
    target: usize,
}

impl Shared {
    fn post(&self, event: Event) {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event);
        if !self.posted.swap(true, Ordering::SeqCst) {
            // SAFETY: posting to a destroyed window fails harmlessly.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(self.target as *mut _)),
                    WM_APP_ICONS,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }
}

pub struct IconWorker {
    shared: Arc<Shared>,
}

impl IconWorker {
    /// Starts the worker; it posts `WM_APP_ICONS` to `target` once the
    /// system image list is available.
    pub fn start(target: HWND) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            events: Mutex::new(Vec::new()),
            posted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            target: target.0 as usize,
        });
        let worker = shared.clone();
        let spawned = thread::Builder::new()
            .name("icons".into())
            .spawn(move || run(&worker));
        if let Err(error) = spawned {
            // Panels work without icons.
            ferrum_core::metrics::log(format_args!("could not start icon worker: {error}"));
        }
        Self { shared }
    }

    fn request(&self, request: Request) {
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.push_back(request);
        if queue.len() > QUEUE_LIMIT
            && let Some(dropped) = queue.pop_front()
        {
            // Tell the cache, so the row is asked for again when repainted.
            self.shared.post(Event::Icon {
                side: dropped.side,
                generation: dropped.generation,
                key: dropped.key,
                shared_ext: None,
                icon: None,
            });
        }
        drop(queue);
        self.shared.wake.notify_one();
    }

    /// Forgets queued requests of `side` that belong to an older location.
    fn purge(&self, side: Side, generation: u64) {
        self.shared
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|r| r.side != side || r.generation == generation);
    }

    fn take_events(&self) -> Vec<Event> {
        self.shared.posted.store(false, Ordering::SeqCst);
        std::mem::take(&mut *self.shared.events.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

impl Drop for IconWorker {
    fn drop(&mut self) {
        // The thread may be inside a shell call; it is not joined.
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
    }
}

fn run(shared: &Shared) {
    // SAFETY: initialises COM for this thread only; balanced at the end.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };

    let (list, folder) = class_icon("folder", FILE_ATTRIBUTE_DIRECTORY);
    let (_, file) = class_icon("file", FILE_ATTRIBUTE_NORMAL);
    if list != 0 {
        shared.post(Event::Ready { list, folder, file });
        loop {
            let request = {
                let queue = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                let mut queue = shared
                    .wake
                    .wait_while(queue, |q| {
                        q.is_empty() && !shared.stop.load(Ordering::SeqCst)
                    })
                    .unwrap_or_else(|e| e.into_inner());
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                queue.pop_back()
            };
            let Some(request) = request else { continue };
            let icon = entry_icon(&request.path, request.directory);
            shared.post(Event::Icon {
                side: request.side,
                generation: request.generation,
                key: request.key,
                shared_ext: request.shared_ext,
                icon,
            });
        }
    } else {
        ferrum_core::metrics::log(format_args!("system image list unavailable"));
    }

    if com.is_ok() {
        // SAFETY: matches the successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// The icon a name gets from its type alone, without touching the disk.
/// Returns the system image list handle (0 on failure) and the index.
fn class_icon(name: &str, attributes: FILE_FLAGS_AND_ATTRIBUTES) -> (isize, i32) {
    let name = wide(name.as_ref());
    let mut info = SHFILEINFOW::default();
    // SAFETY: `name` is NUL-terminated; `info` is a valid out-parameter of
    // the size passed. SHGFI_SYSICONINDEX returns the image list handle.
    let list = unsafe {
        SHGetFileInfoW(
            PCWSTR(name.as_ptr()),
            attributes,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        )
    };
    (list as isize, info.iIcon)
}

/// The icon and overlay of an existing entry.
fn entry_icon(path: &Path, directory: bool) -> Option<Icon> {
    let attributes = if directory {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let full = wide(path.as_os_str());
    if full.len() > 260 {
        // Too long for the shell: fall back to the type's icon.
        let name = path.file_name()?.to_string_lossy();
        let (list, index) = class_icon(&name, attributes);
        return (list != 0).then_some(Icon { index, overlay: 0 });
    }
    let mut info = SHFILEINFOW::default();
    // Overlays need SHGFI_ICON; the icon handle is destroyed right away.
    let flags: SHGFI_FLAGS = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_ICON | SHGFI_OVERLAYINDEX;
    // SAFETY: `full` is NUL-terminated; `info` is a valid out-parameter.
    let found = unsafe {
        SHGetFileInfoW(
            PCWSTR(full.as_ptr()),
            attributes,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if !info.hIcon.is_invalid() {
        // SAFETY: the shell created this icon for us.
        let _ = unsafe { DestroyIcon(info.hIcon) };
    }
    (found != 0).then_some(Icon {
        index: info.iIcon & 0x00FF_FFFF,
        overlay: (info.iIcon as u32 >> 24) as u8,
    })
}

#[derive(Default)]
struct SideCache {
    generation: u64,
    known: HashMap<Key, Icon>,
    pending: HashSet<Key>,
}

/// What the UI knows about icons. UI thread only.
#[derive(Default)]
pub struct IconCache {
    generic: Option<(i32, i32)>,
    by_ext: HashMap<String, i32>,
    sides: [SideCache; 2],
}

/// What `WM_APP_ICONS` changed.
#[derive(Debug, Default)]
pub struct Arrived {
    /// The system image list became available (as a raw HIMAGELIST).
    pub image_list: Option<isize>,
    /// Panels with new icons to paint.
    pub repaint: [bool; 2],
}

impl IconCache {
    /// Forgets a side's icons after it moved to another location.
    pub fn reset(&mut self, side: Side, worker: &IconWorker) {
        let cache = &mut self.sides[side.index()];
        cache.generation += 1;
        cache.known.clear();
        cache.pending.clear();
        worker.purge(side, cache.generation);
    }

    /// The icon to paint for a row now, asking the worker for the real one
    /// when it is not known yet. `None` before the image list is ready.
    pub fn icon(
        &mut self,
        side: Side,
        location: Option<&Path>,
        row: Row<'_>,
        worker: &IconWorker,
    ) -> Option<Icon> {
        let (folder, file) = self.generic?;
        let Row::Entry { entry, .. } = row else {
            return Some(Icon {
                index: folder,
                overlay: 0,
            });
        };
        let cache = &mut self.sides[side.index()];
        let key = (entry.sort_key().to_owned(), entry.modified());
        if let Some(&icon) = cache.known.get(&key) {
            return Some(icon);
        }
        if let Some(location) = location
            && cache.pending.insert(key.clone())
        {
            worker.request(Request {
                side,
                generation: cache.generation,
                key,
                path: location.join(entry.name()),
                directory: entry.is_dir(),
                shared_ext: (!entry.is_dir())
                    .then(|| class_extension(entry.sort_key()))
                    .flatten()
                    .map(str::to_owned),
            });
        }
        let index = if entry.is_dir() {
            folder
        } else {
            self.by_ext.get(entry.sort_ext()).copied().unwrap_or(file)
        };
        Some(Icon { index, overlay: 0 })
    }

    /// Takes the worker's results.
    pub fn receive(&mut self, worker: &IconWorker) -> Arrived {
        let mut arrived = Arrived::default();
        for event in worker.take_events() {
            match event {
                Event::Ready { list, folder, file } => {
                    self.generic = Some((folder, file));
                    arrived.image_list = Some(list);
                }
                Event::Icon {
                    side,
                    generation,
                    key,
                    shared_ext,
                    icon,
                } => {
                    let cache = &mut self.sides[side.index()];
                    if generation != cache.generation {
                        continue;
                    }
                    cache.pending.remove(&key);
                    let Some(icon) = icon else { continue };
                    if let Some(ext) = shared_ext {
                        self.by_ext.insert(ext, icon.index);
                    }
                    if cache.known.len() >= CACHE_LIMIT {
                        cache.known.clear();
                    }
                    cache.known.insert(key, icon);
                    arrived.repaint[side.index()] = true;
                }
            }
        }
        arrived
    }
}

/// The extension of a case-folded file name when files of that type share
/// one icon.
fn class_extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty() && !OWN_ICON.contains(&ext)).then_some(ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shared_type_icons_are_reused_by_extension() {
        assert_eq!(class_extension("report.pdf"), Some("pdf"));
        assert_eq!(class_extension("archive.tar.gz"), Some("gz"));
        assert_eq!(class_extension("setup.exe"), None);
        assert_eq!(class_extension("shortcut.lnk"), None);
        assert_eq!(class_extension(".gitignore"), None);
        assert_eq!(class_extension("makefile"), None);
    }
}
