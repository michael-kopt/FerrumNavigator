//! F3 and F4: looking at files and editing them, wherever they are.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ferrum_core::Enumerator;
use ferrum_core::archive::pack::{LEVEL, Packing};
use ferrum_core::archive::rar::Locked;
use ferrum_core::archive::{Extracting, Format};
use ferrum_core::edit;
use ferrum_core::picture;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::settings::editor_command;
use ferrum_core::tuning;
use ferrum_core::{Side, ViewChange};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, PostMessageW};

use super::{App, Background, Member, Unpacked, WM_APP_UNPACKED, post_error};
use crate::files::copy_ops::WindowsOps;
use crate::files::shell;
use crate::remote::edited;
use crate::remote::lent;
use crate::ui::format;
use crate::view::editor;
use crate::view::viewer::{self, Subject};
use crate::window::transfer;

/// A file on a device, for the viewer.
pub fn read_from_device(path: &Path, cancel: &AtomicBool) -> std::io::Result<Subject> {
    let most = tuning::numbers().archive_view_mb * 1024 * 1024;
    let go_on = || !cancel.load(Ordering::Relaxed);
    let bytes = device::read_whole(path, most, &go_on)?;
    Ok(Subject::Read(path.to_path_buf(), bytes))
}

impl App {
    /// The file under the cursor in `side`, or a beep when it is a folder.
    pub(super) fn cursor_file(&self, side: Side) -> Option<PathBuf> {
        let file = self
            .nav
            .try_borrow()
            .ok()
            .and_then(|nav| nav.panel(side).cursor_file());
        if file.is_none() {
            // SAFETY: plays the system warning sound.
            let _ = unsafe { MessageBeep(MB_ICONWARNING) };
        }
        file
    }

    /// F3: opens the cursor file in a viewer window.
    pub(super) fn view_file(&self, side: Side) {
        let Some(path) = self.cursor_file(side) else {
            return;
        };
        if self.needs_reading(side) {
            self.unpack(side, path, false);
        } else {
            let others = match self.nav.try_borrow() {
                Ok(nav) if picture::is_named(&path) => nav.panel(side).pictures(),
                _ => Vec::new(),
            };
            self.show_viewer(Subject::File(path), others);
        }
    }

    fn show_viewer(&self, subject: Subject, others: Vec<PathBuf>) {
        if let Err(message) = viewer::open(subject, others, self.hwnd) {
            post_error(self.hwnd.0 as usize, message);
        }
    }

    /// Reads a file in an archive or on a device on a thread and then shows
    /// it, or opens it in the editor. Esc stops; so does another file.
    pub(super) fn unpack(&self, side: Side, path: PathBuf, edit: bool) {
        self.stop_unpacking();
        let cancel = Arc::new(AtomicBool::new(false));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let on_device = device::is_on(&path);
        let doing = if on_device { "Reading" } else { "Unpacking" };
        self.view(side)
            .show_message(&format!("{doing} {name}\u{2026} (Esc stops)"));
        self.unpacking.replace(Some(Background {
            side,
            cancel: cancel.clone(),
        }));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("unpack".to_owned())
            .spawn(move || {
                let content = if on_device {
                    edit::on_device::stamp(&path).and_then(|stamp| {
                        Ok(match read_from_device(&path, &cancel)? {
                            Subject::Read(_, bytes) if edit => Member::Edit(bytes, stamp),
                            subject => Member::View(subject),
                        })
                    })
                } else if edit {
                    edit::archived::stamp(&archives, &path).and_then(|stamp| {
                        let bytes = archives.to_edit(&path, &cancel)?;
                        Ok(Member::Edit(bytes, stamp))
                    })
                } else {
                    let content = archives.content(&path, &cancel);
                    content.map(|c| Member::View(Subject::Member(path.clone(), Arc::new(c))))
                };
                let unpacked: Unpacked = (cancel, path, content);
                let raw = Box::into_raw(Box::new(unpacked));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    if PostMessageW(
                        main,
                        WM_APP_UNPACKED,
                        WPARAM(edit.into()),
                        LPARAM(raw as isize),
                    )
                    .is_err()
                    {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.stop_unpacking();
            self.warn(&format!("Cannot unpack the file:\n{error}"));
        }
    }

    /// Copies a file from a device and opens the copy as Explorer would. Esc
    /// stops; so does another file.
    pub(super) fn lend(&self, side: Side, path: PathBuf) {
        self.fetch(side, path, |path, cancel| {
            lent::lend(path, cancel).map(Member::Open)
        });
    }

    /// Gets a copy of a file on a thread, for another program.
    fn fetch(
        &self,
        side: Side,
        path: PathBuf,
        copy: impl FnOnce(&Path, &AtomicBool) -> std::io::Result<Member> + Send + 'static,
    ) {
        self.stop_unpacking();
        let cancel = Arc::new(AtomicBool::new(false));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.view(side)
            .show_message(&format!("Opening {name}\u{2026} (Esc stops)"));
        self.unpacking.replace(Some(Background {
            side,
            cancel: cancel.clone(),
        }));
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("lend".to_owned())
            .spawn(move || {
                let copy = copy(&path, &cancel);
                let raw = Box::into_raw(Box::new((cancel, path, copy) as Unpacked));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    let sent = PostMessageW(main, WM_APP_UNPACKED, WPARAM(0), LPARAM(raw as isize));
                    if sent.is_err() {
                        drop(Box::from_raw(raw));
                    }
                }
            });
        if let Err(error) = started {
            self.stop_unpacking();
            self.warn(&format!("Cannot open the file:\n{error}"));
        }
    }

    /// Returns whether there was anything to stop.
    pub(super) fn stop_unpacking(&self) -> bool {
        let Some(unpacking) = self.unpacking.take() else {
            return false;
        };
        unpacking.cancel.store(true, Ordering::Relaxed);
        self.restore_status(unpacking.side);
        true
    }

    pub(super) fn restore_status(&self, side: Side) {
        if let Ok(nav) = self.nav.try_borrow() {
            let change = ViewChange {
                status: true,
                ..ViewChange::default()
            };
            self.view(side)
                .apply(&change, nav.panel(side), &self.separator);
        }
    }

    pub(super) fn on_unpacked(&self, (cancel, path, content): Unpacked, edit: bool) {
        // A stopped one may still arrive.
        let current = self
            .unpacking
            .borrow()
            .as_ref()
            .is_some_and(|u| Arc::ptr_eq(&u.cancel, &cancel));
        if !current {
            return;
        }
        let side = self.unpacking.take().map(|unpacking| unpacking.side);
        if let Some(side) = side {
            self.restore_status(side);
        }
        if let Err(error) = &content
            && let Some(locked) = Locked::of(error)
            && let Some(archive) = path.parent().and_then(|at| self.archives.archive_of(at))
            && let Some(side) = side
        {
            if crate::window::password::unlock(self.hwnd, &self.archives, &archive, locked) {
                self.unpack(side, path, edit);
            }
            return;
        }
        match content {
            Ok(Member::View(subject)) => self.show_viewer(subject, Vec::new()),
            Ok(Member::Open(copy)) => {
                let target = self.hwnd.0 as usize;
                shell::open(copy, move |message| post_error(target, message));
            }
            Ok(Member::Outside(fetched)) => {
                let copy = edited::add(self.hwnd, fetched);
                self.edit_path(&copy);
            }
            Ok(Member::Edit(bytes, stamp)) => {
                let archive = path.parent().and_then(|at| self.archives.archive_of(at));
                let way = match archive {
                    Some(archive) => editor::Way::Archive(self.way_into(archive)),
                    None if device::is_on(&path) => editor::Way::Device,
                    None => return,
                };
                let packed = editor::Packed {
                    way,
                    main: self.hwnd,
                };
                if let Err(message) = editor::open_packed(&path, bytes, stamp, packed) {
                    self.warn(&message);
                }
            }
            Err(error) if edit => self.warn(&editor::cannot_edit(&path, &error.to_string())),
            Err(error) => self.warn(&format!("Cannot open {}:\n{error}", path.shown())),
        }
    }

    /// How the editor changes files in an archive.
    fn way_into(&self, archive: PathBuf) -> edit::archived::Way {
        let archives = self.archives.clone();
        edit::archived::Way {
            ops: Arc::new(Extracting::new(WindowsOps, archives.clone())),
            packing: Packing {
                archive,
                local: format::from_clock,
                clock: format::to_clock,
                level: LEVEL,
                remove_sources: false,
                rar: archives.rar(),
            },
            archives,
            temp: std::env::temp_dir(),
        }
    }

    /// F4: opens the cursor file in the editor of this program, or in the
    /// one from the settings.
    pub(super) fn edit_file(&self, side: Side, external: bool) {
        let Some(path) = self.cursor_file(side) else {
            return;
        };
        if external && device::abilities(&path).far {
            self.edit_copy(side, path);
        } else if external {
            self.edit_path(&path);
        } else if self.needs_reading(side) {
            if editor::come_to(&path) {
                return;
            }
            let archive = path.parent().and_then(|at| self.archives.archive_of(at));
            let format = archive.and_then(|archive| Format::of(archive.file_name()?));
            if format == Some(Format::Rar) && self.archives.rar().is_none() {
                return self.warn(transfer::NEEDS_RAR);
            }
            self.unpack(side, path, true);
        } else if let Err(message) = editor::open(&path, self.hwnd) {
            post_error(self.hwnd.0 as usize, message);
        }
    }

    /// Alt+F3 on a server: opens a copy in the editor from the settings, which
    /// goes back whenever it was saved.
    fn edit_copy(&self, side: Side, path: PathBuf) {
        if let Some(copy) = edited::copy_of(&path) {
            return self.edit_path(&copy);
        }
        let known = edited::known(&path);
        self.fetch(side, path, move |path, cancel| {
            edited::fetch(path, known, cancel).map(Member::Outside)
        });
    }

    /// Opens `path` in the editor from the settings.
    pub(super) fn edit_path(&self, path: &Path) {
        let (program, params) = editor_command(&self.prefs.borrow().editor, path);
        let target = self.hwnd.0 as usize;
        let directory = path.parent().map(Path::to_path_buf);
        shell::launch(program, params, directory, move |message| {
            post_error(target, message)
        });
    }
}
