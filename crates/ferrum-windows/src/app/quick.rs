//! Ctrl+Q: the file under the cursor in place of the other panel.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime};

use ferrum_core::keymap::Keymap;
use ferrum_core::panel::branch::{self, Contents};
use ferrum_core::panel::loader::online_only;
use ferrum_core::panel::requests::UnderCursor;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::tuning;
use ferrum_core::{Command, Side, ViewChange, text};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VIRTUAL_KEY};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, IsChild, KillTimer, PostMessageW, SW_SHOW, SetTimer, ShowWindow,
};

use super::{App, QUICK_TIMER, Quick, QuickLoaded, WM_APP_QUICK_LOADED, archive_progress};
use crate::app::actions::pressed;
use crate::app::viewing::read_from_device;
use crate::files::drives;
use crate::view::viewer::{self, Opened, Subject};

/// The quick view or its field to search in.
pub(super) fn quick_has_focus(quick: HWND) -> bool {
    // SAFETY: compares windows of this thread.
    unsafe {
        let focus = GetFocus();
        focus == quick || IsChild(quick, focus).as_bool()
    }
}

/// Hands something to show to the main window, for the quick view.
fn post_quick(main: usize, cancel: Arc<AtomicBool>, loaded: Opened) {
    let raw = Box::into_raw(Box::new((cancel, loaded) as QuickLoaded));
    // SAFETY: on success the main window takes ownership of the box; on
    // failure it is reclaimed here.
    unsafe {
        let main = Some(HWND(main as *mut _));
        let lparam = LPARAM(raw as isize);
        if PostMessageW(main, WM_APP_QUICK_LOADED, WPARAM(0), lparam).is_err() {
            drop(Box::from_raw(raw));
        }
    }
}

impl App {
    /// Ctrl+Q: shows the file under the cursor in place of the panel that is
    /// not `side`, or that panel again.
    pub(super) fn toggle_quick(&self, side: Side) {
        self.execute(Command::Activate(side));
        if self.quick.borrow().is_some() {
            return self.close_quick();
        }
        let hwnd = match viewer::create_quick(self.hwnd) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                return self.warn(&format!("Cannot open the quick view:\n{error}"));
            }
        };
        let side = side.other();
        self.quick.replace(Some(Quick {
            hwnd,
            side,
            shown: UnderCursor::Nothing,
            cancel: Arc::default(),
        }));
        self.view(side).set_cover(Some(hwnd));
        self.view(side).set_title(" Quick view");
        self.layout();
        // SAFETY: shows the new child window.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };
        self.follow_quick();
    }

    fn close_quick(&self) {
        let Some(quick) = self.quick.take() else {
            return;
        };
        quick.cancel.store(true, Ordering::Relaxed);
        self.view(quick.side).set_cover(None);
        // SAFETY: ends the timer, and destroys a child window of this thread
        // that is not in a message now; the main window hands the focus on
        // to the active panel.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), QUICK_TIMER);
            if quick_has_focus(quick.hwnd) {
                let _ = SetFocus(Some(self.hwnd));
            }
            let _ = DestroyWindow(quick.hwnd);
        }
        if let Ok(nav) = self.nav.try_borrow() {
            let all = ViewChange {
                location: true,
                layout: true,
                status: true,
                ..ViewChange::default()
            };
            self.view(quick.side)
                .apply(&all, nav.panel(quick.side), &self.separator);
        }
        self.layout();
    }

    /// Has the quick view show what is under the cursor now, a moment later:
    /// a key held down goes past many files. Closes it when the panel it
    /// covers is wanted.
    pub(super) fn follow_quick(&self) {
        let covered = self.quick.borrow().as_ref().map(|quick| quick.side);
        let Some(side) = covered else {
            return;
        };
        let wanted = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            (nav.active() != side).then(|| nav.panel(side.other()).under_cursor())
        };
        let Some(wanted) = wanted else {
            return self.close_quick();
        };
        let mut quick = self.quick.borrow_mut();
        let Some(quick) = quick.as_mut().filter(|quick| quick.shown != wanted) else {
            return;
        };
        quick.shown = wanted;
        quick.cancel.store(true, Ordering::Relaxed);
        quick.cancel = Arc::default();
        // SAFETY: (re)starts a timer of the live main window.
        unsafe {
            SetTimer(
                Some(self.hwnd),
                QUICK_TIMER,
                tuning::numbers().quick_view_ms as u32,
                None,
            )
        };
    }

    /// Reads what the quick view is to show, on a thread.
    pub(super) fn load_quick(&self) {
        // SAFETY: ends a timer of the live main window.
        let _ = unsafe { KillTimer(Some(self.hwnd), QUICK_TIMER) };
        let wanted = self.quick.borrow().as_ref().map(|quick| {
            let cancel = quick.cancel.clone();
            (quick.hwnd, quick.side, quick.shown.clone(), cancel)
        });
        let Some((hwnd, side, shown, cancel)) = wanted else {
            return;
        };
        let (path, in_archive) = match shown {
            UnderCursor::Nothing => {
                self.view(side).set_title(" Quick view");
                return viewer::show(hwnd, Opened::note(""));
            }
            UnderCursor::Folder {
                path,
                modified,
                needs_reading,
            } => return self.count_quick((hwnd, side), path, modified, needs_reading, cancel),
            UnderCursor::File {
                path,
                needs_reading,
                ..
            } => (path, needs_reading),
        };
        self.view(side).set_title(&format!(" {}", path.shown()));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("quick-view".to_owned())
            .spawn(move || {
                let loaded = if device::is_on(&path) {
                    read_from_device(&path, &cancel).and_then(Opened::new)
                } else if in_archive {
                    let content = archives.content(&path, &cancel);
                    content.and_then(|content| {
                        Opened::new(Subject::Member(path.clone(), Arc::new(content)))
                    })
                } else if online_only(&path) {
                    let note = "This file is not on this computer. F3 fetches and shows it.";
                    Ok(Opened::note(note))
                } else {
                    Opened::new(Subject::File(path))
                };
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let loaded = loaded.unwrap_or_else(|error| {
                    Opened::note(&format!("This file cannot be shown:\n{error}"))
                });
                post_quick(target, cancel, loaded);
            });
        if let Err(error) = started {
            viewer::show(hwnd, Opened::note(&error.to_string()));
        }
    }

    /// Shows how much space a folder takes. It is counted on a thread, which
    /// also tells how far it is.
    fn count_quick(
        &self,
        (hwnd, side): (HWND, Side),
        path: PathBuf,
        modified: Option<SystemTime>,
        in_archive: bool,
        cancel: Arc<AtomicBool>,
    ) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.view(side).set_title(&format!(" {name}"));
        let mut head = format!("{name}\n\nFolder");
        if let Some(modified) = modified {
            head.push_str(&format!(", {}", crate::ui::format::date_time(modified)));
        }
        let (archives, target) = (self.archives.clone(), self.hwnd.0 as usize);
        let separator = self.separator.clone();
        let started = std::thread::Builder::new()
            .name("quick-view".to_owned())
            .spawn(move || {
                // Of what an archive takes only its own size is known.
                let cluster = (!in_archive).then(|| drives::cluster_size(&path)).flatten();
                let note = |found: &Contents, more: &str| {
                    let space = text::space(found, cluster.is_some(), &separator);
                    let note = Opened::note(&format!("{head}\n\n{space}{more}"));
                    post_quick(target, cancel.clone(), note);
                };
                let mut told = Instant::now();
                let go_on = &mut |found: &Contents| {
                    if told.elapsed() > archive_progress() {
                        told = Instant::now();
                        note(found, "\n\nCounting\u{2026}");
                    }
                    !cancel.load(Ordering::Relaxed)
                };
                let found = branch::contents(&*archives, &path, cluster.unwrap_or(0), go_on);
                if let Some(found) = found {
                    note(&found, "");
                }
            });
        if let Err(error) = started {
            viewer::show(hwnd, Opened::note(&error.to_string()));
        }
    }

    pub(super) fn on_quick_loaded(&self, (cancel, loaded): QuickLoaded) {
        // One for another file may still arrive.
        let hwnd = self.quick.borrow().as_ref().and_then(|quick| {
            let current = Arc::ptr_eq(&quick.cancel, &cancel);
            current.then_some(quick.hwnd)
        });
        if let Some(hwnd) = hwnd {
            viewer::show(hwnd, loaded);
        }
    }

    /// A key pressed in the quick view. Only asks whether it is a shortcut
    /// unless `run`.
    pub(super) fn on_quick_key(&self, key: VIRTUAL_KEY, run: bool) -> bool {
        if run {
            let side = self.nav.try_borrow().map(|nav| nav.active());
            return side.is_ok_and(|side| self.on_key(side, key));
        }
        let action = |map: &Keymap| map.action(pressed(key));
        self.keymap
            .try_borrow()
            .is_ok_and(|map| action(&map).is_some())
    }
}
