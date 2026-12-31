//! Marking what differs between the two panels.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ferrum_core::sync::compare;
use ferrum_core::{Command, Side};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::{App, Background, Compared, WM_APP_COMPARED, WM_APP_COMPARING, archive_progress};

impl App {
    /// Compares what the panels show on a thread, and then marks what
    /// differs. Esc stops.
    pub(super) fn compare_panels(&self, side: Side, contents: bool, hide_same: bool) {
        self.stop_comparing();
        self.execute(Command::Activate(side));
        let Ok(sides) = self.nav.try_borrow().map(|nav| nav.compared()) else {
            return;
        };
        let sides = match sides {
            Ok(sides) => sides,
            Err(why) => return self.warn(&why),
        };
        let options = compare::Options {
            tolerance: Duration::from_secs(self.prefs.borrow().compare_seconds),
            contents,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.view(side)
            .show_message("Comparing\u{2026} (Esc stops)");
        self.comparing.replace(Some(Background {
            side,
            cancel: cancel.clone(),
        }));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("compare".to_owned())
            .spawn(move || {
                let mut told = Instant::now();
                let found =
                    compare::compare(&sides, options, &*archives, &cancel, &mut |percent| {
                        if told.elapsed() < archive_progress() {
                            return;
                        }
                        told = Instant::now();
                        let main = Some(HWND(target as *mut _));
                        let percent = WPARAM(usize::from(percent));
                        // SAFETY: a plain message without pointers.
                        let _ = unsafe { PostMessageW(main, WM_APP_COMPARING, percent, LPARAM(0)) };
                    });
                let compared: Compared = (cancel, sides, options, hide_same, found);
                let raw = Box::into_raw(Box::new(compared));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    if PostMessageW(main, WM_APP_COMPARED, WPARAM(0), LPARAM(raw as isize)).is_err()
                    {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.stop_comparing();
            self.warn(&format!("Cannot compare the panels:\n{error}"));
        }
    }

    pub(super) fn stop_comparing(&self) -> bool {
        let Some(comparing) = self.comparing.take() else {
            return false;
        };
        comparing.cancel.store(true, Ordering::Relaxed);
        self.restore_status(comparing.side);
        true
    }

    pub(super) fn on_compared(&self, (cancel, sides, options, hide_same, found): Compared) {
        // A stopped one may still arrive.
        let current = self
            .comparing
            .borrow()
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(&c.cancel, &cancel));
        if !current {
            return;
        }
        self.stop_comparing();
        let Ok(found) = found else {
            return;
        };
        let marked = match self.nav.try_borrow_mut() {
            Ok(mut nav) => nav.mark_compared(sides, &found, hide_same),
            Err(_) => None,
        };
        let Some((effects, hidden)) = marked else {
            return self.warn(
                "The panels changed while they were compared. Nothing was marked; compare again.",
            );
        };
        self.apply(effects);
        let mut text = found.text(options, hidden, &self.separator);
        if hide_same && found.same > 0 {
            text.push_str("\n\nThe same files are hidden. Esc shows them again.");
        }
        self.inform(&text);
    }
}
