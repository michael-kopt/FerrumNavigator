//! Marked files: their lists, names on the clipboard and sizes of folders.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ferrum_core::keymap::Action;
use ferrum_core::panel::branch::{self, Contents};
use ferrum_core::{Command, Filter, Navigator, Side, text};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::{App, WM_APP_SIZED, beep};
use crate::ui::clipboard;
use crate::ui::file_dialog;

impl App {
    /// Puts the paths as the server has them on the clipboard; without `names`
    /// that of the folder.
    pub(super) fn copy_server_paths(&self, side: Side, folder: &Path, names: &[OsString]) {
        let there = |path: &Path| {
            let path = ferrum_core::remote::servers::remote_path(path);
            String::from_utf8_lossy(&path).into_owned()
        };
        let paths: Vec<String> = match names {
            [] => vec![there(folder)],
            names => names.iter().map(|name| there(&folder.join(name))).collect(),
        };
        let message = match clipboard::set_text(self.hwnd, &paths.join("\r\n")) {
            Ok(()) if paths.len() == 1 => format!("On the clipboard: {}", paths[0]),
            Ok(()) => {
                let digits = text::group_digits(paths.len() as u64, &self.separator);
                format!("{digits} paths are on the clipboard.")
            }
            Err(error) => {
                return self.warn(&format!("Cannot use the clipboard:\n{}", error.message()));
            }
        };
        self.view(side).show_message(&message);
    }

    /// Marks and filters that say in the status line what came of them.
    pub(super) fn mark_action(&self, side: Side, action: Action) {
        use Action as A;
        let count = |count: usize, what: &str| {
            let digits = text::group_digits(count as u64, &self.separator);
            let one = if count == 1 { "item" } else { "items" };
            format!("{digits} {one} {what}")
        };
        let marked = || {
            let nav = self.nav.try_borrow();
            nav.map(|nav| nav.panel(side).marked_keys())
                .unwrap_or_default()
        };
        let say = |text: &str| self.view(side).show_message(text);
        match action {
            A::MarkSameExtension => {
                let mut on_file = false;
                self.edit_model(|nav| {
                    let effects = nav.mark_same_extension();
                    on_file = effects.is_some();
                    effects.unwrap_or_default()
                });
                if !on_file {
                    beep();
                }
            }
            A::ShowAll => self.edit_model(Navigator::drop_filter),
            A::ShowPrograms => self.edit_model(|nav| nav.show_only(Some(Filter::programs()))),
            A::RestoreMarks => {
                if !self.nav.try_borrow().is_ok_and(|nav| nav.has_saved_marks()) {
                    return say("There are no marks to restore.");
                }
                self.execute(Command::RestoreMarks);
                say(&count(marked().len(), "marked again"));
            }
            A::LoadMarksFromFile => self.load_marks(side),
            _ => {
                let keys = marked();
                if keys.is_empty() {
                    return say("Nothing is marked.");
                }
                match action {
                    A::ShowMarked => {
                        self.edit_model(|nav| nav.show_only(Some(Filter::only(keys))));
                    }
                    A::SaveMarks => {
                        self.execute(Command::SaveMarks);
                        say(&count(keys.len(), "saved. Restore marks brings them back."));
                    }
                    _ => self.save_marks(side),
                }
            }
        }
    }

    /// The marked items as a text file, one on each line, folders with a
    /// backslash.
    fn save_marks(&self, side: Side) {
        let lines: String = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            nav.panel(side).marks_as_text()
        };
        let Some(path) = file_dialog::ask_marks_file(self.hwnd, true) else {
            return;
        };
        // The mark at the start tells other programs that it is UTF-8.
        if let Err(error) = std::fs::write(&path, format!("\u{FEFF}{lines}")) {
            self.warn(&format!("Cannot save the marks:\n{error}"));
        }
    }

    fn load_marks(&self, side: Side) {
        let Some(path) = file_dialog::ask_marks_file(self.hwnd, false) else {
            return;
        };
        let lines = std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| ferrum_core::jobs::rename::read_lines(&bytes));
        let lines = match lines {
            Ok(lines) => lines,
            Err(error) => return self.warn(&format!("Cannot load the marks:\n{error}")),
        };
        let mut missing = 0;
        self.edit_model(|nav| {
            let (effects, not_shown) = nav.mark_listed(&lines);
            missing = not_shown;
            effects
        });
        if missing > 0 {
            let digits = text::group_digits(missing as u64, &self.separator);
            let message = format!("Not in this panel, so not marked: {digits} of the file");
            self.view(side).show_message(&message);
        }
    }

    /// Puts the marked items, or the one under the cursor, on the clipboard.
    pub(super) fn copy_names(&self, side: Side, with_path: bool, with_details: bool) {
        let lines: Vec<String> = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let date = &crate::ui::format::date_time as &dyn Fn(_) -> _;
            let details = with_details.then_some(date);
            nav.panel(side).names_as_text(with_path, details)
        };
        if lines.is_empty() {
            beep();
            return;
        }
        let message = match clipboard::set_text(self.hwnd, &lines.join("\r\n")) {
            Ok(()) if lines.len() == 1 => "1 name is on the clipboard.".to_owned(),
            Ok(()) => {
                let digits = text::group_digits(lines.len() as u64, &self.separator);
                format!("{digits} names are on the clipboard.")
            }
            Err(error) => {
                return self.warn(&format!("Cannot use the clipboard:\n{}", error.message()));
            }
        };
        self.view(side).show_message(&message);
    }

    /// Adds up what is in the folder under the cursor, on a thread.
    pub(super) fn size_folder(&self, side: Side) {
        let Ok(nav) = self.nav.try_borrow() else {
            return;
        };
        let request = nav.panel(side).request();
        let folder = nav.panel(side).folder_to_size();
        let shown = [Side::Left, Side::Right].map(|side| nav.panel(side).request());
        drop(nav);
        let Some((key, path)) = folder else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut sizing = self.sizing.borrow_mut();
        // Of folders that are not shown any more nobody wants to know.
        sizing.retain(|(side, request, cancel)| {
            let wanted = shown[side.index()] == *request && Arc::strong_count(cancel) > 1;
            if !wanted {
                cancel.store(true, Ordering::Relaxed);
            }
            wanted
        });
        sizing.push((side, request, cancel.clone()));
        drop(sizing);
        let counted = key.clone();
        let (archives, target) = (self.archives.clone(), self.hwnd.0 as usize);
        // Without a thread it stays a folder without a size.
        let started = std::thread::Builder::new()
            .name("folder-size".to_owned())
            .spawn(move || {
                let go_on = &mut |_: &Contents| !cancel.load(Ordering::Relaxed);
                let Some(found) = branch::contents(&*archives, &path, 0, go_on) else {
                    return;
                };
                let raw = Box::into_raw(Box::new((side, request, key, found.bytes)));
                // SAFETY: on success the window takes ownership of the box; on
                // failure it is reclaimed here.
                unsafe {
                    let lparam = LPARAM(raw as isize);
                    let target = Some(HWND(target as *mut _));
                    if PostMessageW(target, WM_APP_SIZED, WPARAM(0), lparam).is_err() {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if started.is_ok() {
            self.edit_model(|nav| nav.count_folder(side, &counted));
        }
    }
}
