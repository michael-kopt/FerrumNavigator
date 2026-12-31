//! Row icons.
//!
//! By default every row gets a generic glyph for its kind (`glyphs.rs`),
//! like Total Commander's standard icons: no shell call, no third-party icon
//! or overlay handler loaded into the process, instant for any number of
//! rows, and sharp at every DPI. The setting `icons` picks another mode:
//!
//! - `generic` (default): glyphs only.
//! - `programs`: real shell icons for files that carry their own icon
//!   (programs, shortcuts, icon files), glyphs for everything else.
//! - `original`: real shell icons, with overlays, for every entry.
//! - `none`: no icons.
//!
//! Real icons are looked up by one background thread with its own STA COM
//! apartment, newest request first through a bounded queue, because shell
//! handlers can load DLLs, touch the network or hang. A row shows its glyph
//! (or the icon last seen for its extension) until the real one arrives; the
//! worker hands back an `HICON` that the UI copies into the panel image list.
//!
//! Thread contract: `IconCache` lives on the UI thread; the worker talks
//! back only through the shared event list and `WM_APP_ICONS`.
//!
//! Known limits: real icons come at the system small-icon size and are
//! scaled to the panel's DPI; paths of `MAX_PATH` or more keep their glyph.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::SystemTime;

use ferrum_core::panel::icon_kind::is_link;
use ferrum_core::{IconKind, Row, Side};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Controls::{
    HIMAGELIST, ILC_COLOR32, ImageList_Create, ImageList_Destroy, ImageList_ReplaceIcon,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ADDOVERLAYS, SHGFI_ICON, SHGFI_OVERLAYINDEX, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, PostMessageW, WM_APP};
use windows::core::PCWSTR;

use crate::app::panel_view::Palette;
use crate::ui::glyphs;
use ferrum_core::settings::Icons;
use ferrum_core::tuning;

/// Posted to the main window when icon results are waiting.
pub const WM_APP_ICONS: u32 = WM_APP + 3;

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

/// A real icon: the system image index and overlay identify it; `icon` is
/// an icon handle the receiver must destroy.
struct ShellIcon {
    system: i32,
    overlay: u8,
    icon: isize,
}

struct Event {
    side: Side,
    generation: u64,
    key: Key,
    shared_ext: Option<String>,
    /// `None` when the request was dropped or the lookup failed.
    icon: Option<ShellIcon>,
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

struct IconWorker {
    shared: Arc<Shared>,
}

impl IconWorker {
    fn start(target: HWND) -> Self {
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
            // Rows keep their glyphs.
            ferrum_core::metrics::log(format_args!("could not start icon worker: {error}"));
        }
        Self { shared }
    }

    fn request(&self, request: Request) {
        let mut queue = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.push_back(request);
        if queue.len() > tuning::numbers().icon_queue as usize
            && let Some(dropped) = queue.pop_front()
        {
            // Tell the cache, so the row is asked for again when repainted.
            self.shared.post(Event {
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
        let icon = shell_icon(&request.path, request.directory);
        shared.post(Event {
            side: request.side,
            generation: request.generation,
            key: request.key,
            shared_ext: request.shared_ext,
            icon,
        });
    }
    if com.is_ok() {
        // SAFETY: matches the successful CoInitializeEx above on this thread.
        unsafe { CoUninitialize() };
    }
}

/// The real icon of an existing entry, with its overlays drawn in.
fn shell_icon(path: &Path, directory: bool) -> Option<ShellIcon> {
    let full: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if full.len() > 260 {
        // The shell call does not take long paths; the glyph stays.
        return None;
    }
    let attributes = if directory {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut info = SHFILEINFOW::default();
    // SAFETY: `full` is NUL-terminated; `info` is a valid out-parameter.
    let found = unsafe {
        SHGetFileInfoW(
            PCWSTR(full.as_ptr()),
            attributes,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON
                | SHGFI_SMALLICON
                | SHGFI_SYSICONINDEX
                | SHGFI_ADDOVERLAYS
                | SHGFI_OVERLAYINDEX,
        )
    };
    if found == 0 || info.hIcon.is_invalid() {
        return None;
    }
    Some(ShellIcon {
        system: info.iIcon & 0x00FF_FFFF,
        overlay: (info.iIcon as u32 >> 24) as u8,
        icon: info.hIcon.0 as isize,
    })
}

fn destroy_icon(icon: isize) {
    // SAFETY: the worker created this icon for us and nothing else owns it.
    let _ = unsafe { DestroyIcon(HICON(icon as *mut _)) };
}

#[derive(Default)]
struct SideCache {
    generation: u64,
    known: HashMap<Key, i32>,
    pending: HashSet<Key>,
}

/// The panels' image list and what each row shows. UI thread only.
pub struct IconCache {
    mode: Icons,
    /// The main window.
    target: HWND,
    list: Option<HIMAGELIST>,
    worker: Option<IconWorker>,
    /// Real icons already in the list, by system index and overlay.
    copied: HashMap<(i32, u8), i32>,
    /// The real icon last seen for an extension whose files share one.
    by_ext: HashMap<String, i32>,
    sides: [SideCache; 2],
}

impl IconCache {
    pub fn new(target: HWND) -> Self {
        if glyphs::register_font().is_none() {
            ferrum_core::metrics::log(format_args!("icon font did not register"));
        }
        Self {
            mode: Icons::default(),
            target,
            list: None,
            worker: None,
            copied: HashMap::new(),
            by_ext: HashMap::new(),
            sides: Default::default(),
        }
    }

    /// Builds the image list for `size`-pixel icons in the colors of
    /// `palette`, and forgets every real
    /// icon (their indices belong to the old list). Returns the new list to
    /// give the panels, and the old one to destroy once they have it.
    pub fn rebuild(
        &mut self,
        mode: Icons,
        size: i32,
        palette: &Palette,
    ) -> (Option<HIMAGELIST>, Option<HIMAGELIST>) {
        self.mode = mode;
        let windows = matches!(mode, Icons::Programs | Icons::Original);
        if windows != self.worker.is_some() {
            self.worker = windows.then(|| IconWorker::start(self.target));
        }
        let old = self.list.take();
        self.list = if mode == Icons::None {
            // An empty one: without any the list still leaves room for icons.
            // SAFETY: creates an image list; destroyed by the caller.
            let empty = unsafe { ImageList_Create(1, size, ILC_COLOR32, 0, 1) };
            (!empty.is_invalid()).then_some(empty)
        } else {
            glyphs::build_image_list(size, palette)
        };
        self.copied.clear();
        self.by_ext.clear();
        for side in [Side::Left, Side::Right] {
            self.reset(side);
        }
        (self.list, old)
    }

    /// Forgets a side's icons after it moved to another location.
    pub fn reset(&mut self, side: Side) {
        let cache = &mut self.sides[side.index()];
        cache.generation += 1;
        cache.known.clear();
        cache.pending.clear();
        if let Some(worker) = &self.worker {
            worker.purge(side, cache.generation);
        }
    }

    /// The image list index to paint for a row now. `None` when icons are off.
    pub fn icon(&mut self, side: Side, location: Option<&Path>, row: Row<'_>) -> Option<i32> {
        if self.mode == Icons::None {
            return None;
        }
        self.list?;
        let generic = glyphs::image_index(IconKind::for_row(row), is_link(row));
        let (Some(worker), Row::Entry { entry, .. }) = (&self.worker, row) else {
            return Some(generic);
        };
        let ext = entry.sort_ext();
        let own_icon = tuning::get().lists.own_icon.iter().any(|own| own == ext);
        if self.mode == Icons::Programs && (entry.is_dir() || !own_icon) {
            return Some(generic);
        }
        let cache = &mut self.sides[side.index()];
        let key = (entry.key().into_owned(), entry.modified());
        if let Some(&index) = cache.known.get(&key) {
            return Some(index);
        }
        // The shell finds nothing at the address of a device.
        let location = location.filter(|at| !ferrum_core::remote::device::is_on(at));
        let shared_ext = (!entry.is_dir() && !ext.is_empty() && !own_icon).then_some(ext);
        if let Some(location) = location
            && cache.pending.insert(key.clone())
        {
            worker.request(Request {
                side,
                generation: cache.generation,
                key,
                path: location.join(entry.path()),
                directory: entry.is_dir(),
                shared_ext: shared_ext.map(str::to_owned),
            });
        }
        let placeholder = shared_ext.and_then(|ext| self.by_ext.get(ext)).copied();
        Some(placeholder.unwrap_or(generic))
    }

    /// Takes the worker's results. Returns the panels to repaint.
    pub fn receive(&mut self) -> [bool; 2] {
        let mut repaint = [false; 2];
        let Some(worker) = &self.worker else {
            return repaint;
        };
        for event in worker.take_events() {
            let cache = &mut self.sides[event.side.index()];
            let current = event.generation == cache.generation;
            if current {
                cache.pending.remove(&event.key);
            }
            let Some(shell) = event.icon else { continue };
            let (Some(list), true) = (self.list, current) else {
                destroy_icon(shell.icon);
                continue;
            };
            let index = match self.copied.get(&(shell.system, shell.overlay)) {
                Some(&index) => index,
                None => {
                    // SAFETY: `list` is live; the list copies the icon.
                    let index =
                        unsafe { ImageList_ReplaceIcon(list, -1, HICON(shell.icon as *mut _)) };
                    if index < 0 {
                        destroy_icon(shell.icon);
                        continue;
                    }
                    self.copied.insert((shell.system, shell.overlay), index);
                    index
                }
            };
            destroy_icon(shell.icon);
            if let Some(ext) = event.shared_ext.filter(|_| shell.overlay == 0) {
                self.by_ext.insert(ext, index);
            }
            if cache.known.len() >= tuning::numbers().icon_cache as usize {
                cache.known.clear();
            }
            cache.known.insert(event.key, index);
            repaint[event.side.index()] = true;
        }
        repaint
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        if let Some(list) = self.list.take() {
            // SAFETY: the panels were created with LVS_SHAREIMAGELISTS and
            // are destroyed before the app state that owns the cache.
            let _ = unsafe { ImageList_Destroy(Some(list)) };
        }
    }
}

/// Destroys an image list the panels no longer use.
pub fn destroy_list(list: HIMAGELIST) {
    // SAFETY: the caller has given the panels a new list first.
    let _ = unsafe { ImageList_Destroy(Some(list)) };
}
