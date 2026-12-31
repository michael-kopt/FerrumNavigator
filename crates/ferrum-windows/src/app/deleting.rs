//! Deleting, and the properties of files: work on items that stay where they are.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ferrum_core::Side;
use ferrum_core::panel::requests::Deleter;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::{App, WM_APP_DELETED, WM_APP_DELETING, beep, post_error};
use crate::files::shell_items;
use crate::files::shell_ops::{self, DeleteMode, Outcome, Watch};
use crate::ui::dialogs::Weight;
use crate::window::properties;
use crate::window::transfer;

impl App {
    /// Returns whether there was anything to stop.
    /// Stops the deletions that are running, if `all`; forgets those that have
    /// ended. Whether there were any.
    pub(super) fn stop_deleting(&self, all: bool) -> bool {
        let mut ended = Vec::new();
        self.deleting.borrow_mut().retain(|(stop, side)| {
            let gone = stop.load(Ordering::Relaxed) || all;
            if gone {
                stop.store(true, Ordering::Relaxed);
                ended.push(*side);
            }
            !gone
        });
        for side in &ended {
            self.restore_status(*side);
        }
        !ended.is_empty()
    }

    /// F8 and Shift+F8: deletes the marked files, or the cursor file, after
    /// asking. Recycling stops for a decision when the bin cannot take an
    /// item (see `shell_ops`).
    pub(super) fn delete_targets(&self, side: Side, mode: DeleteMode) {
        let deletion = match self.nav.try_borrow() {
            Ok(nav) => nav.panel(side).deletion(mode == DeleteMode::Permanent),
            Err(_) => return,
        };
        let Some(deletion) = deletion else {
            return beep();
        };
        if let Deleter::Archive(archive) = &deletion.by
            && let Some(why) = self.cannot_delete_in(archive)
        {
            return self.warn(why);
        }
        let weight = match (&deletion.by, mode) {
            (Deleter::FileManager, _) => Weight::Plain,
            (Deleter::System, DeleteMode::Recycle) => Weight::Think,
            _ => Weight::Final,
        };
        if !self.confirm(&deletion.question, weight) {
            return;
        }
        let (folder, names) = (deletion.folder, deletion.names);
        match deletion.by {
            Deleter::Archive(_) => self.delete_in_archive(folder, names),
            Deleter::Device => self.delete_on_device(side, folder, names),
            Deleter::FileManager => self.show_in_explorer(folder, names),
            Deleter::System => self.delete_here(side, folder, names, mode),
        }
    }

    /// Shows files in Explorer that only it can delete.
    fn show_in_explorer(&self, folder: PathBuf, names: Vec<OsString>) {
        let target = self.hwnd.0 as usize;
        // Explorer may take a while to answer.
        drop(std::thread::Builder::new().spawn(move || {
            if let Err(error) = shell_items::show_in_explorer(&folder, &names) {
                let why = error.message();
                post_error(target, format!("Explorer did not show the files:\n{why}"));
            }
        }));
    }

    /// Has Windows delete files.
    fn delete_here(&self, side: Side, folder: PathBuf, names: Vec<OsString>, mode: DeleteMode) {
        let paths = names.iter().map(|name| folder.join(name)).collect();
        let target = self.hwnd.0 as usize;
        let stop = Arc::new(AtomicBool::new(false));
        self.deleting.borrow_mut().push((stop.clone(), side));
        // Most are done before there is anything to tell.
        let (began, told) = (std::time::Instant::now(), AtomicU32::new(u32::MAX));
        let tell = move |percent: u32| {
            if began.elapsed().as_millis() < 500 || told.swap(percent, Ordering::Relaxed) == percent
            {
                return;
            }
            // SAFETY: carries no pointers.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_DELETING,
                    WPARAM(percent as usize),
                    LPARAM(0),
                )
            };
        };
        let watch = Watch {
            stop: stop.clone(),
            tell: Some(Box::new(tell)),
        };
        shell_ops::delete(self.hwnd, paths, mode, watch, move |outcome| {
            // Tells the window that this one has ended.
            stop.store(true, Ordering::Relaxed);
            let raw = Box::into_raw(Box::new((folder, names)));
            // SAFETY: on success the main window takes ownership of the box;
            // on failure it is reclaimed here.
            unsafe {
                let main = Some(HWND(target as *mut _));
                if PostMessageW(main, WM_APP_DELETED, WPARAM(0), LPARAM(raw as isize)).is_err() {
                    drop(Box::from_raw(raw));
                }
            }
            if let Outcome::Failed(message) = outcome {
                post_error(target, message);
            }
        });
    }

    /// The same on a device, which has no Recycle Bin.
    fn delete_on_device(&self, side: Side, folder: PathBuf, names: Vec<OsString>) {
        let work = |path: &Path, go_on: &mut device::GoOn| match device::delete(path, go_on) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            done => done,
        };
        self.work_there(side, folder, names, ["Deleting", "Not deleted"], work);
    }

    /// Does something with items on a device or a server, on a thread. Esc
    /// stops. `words` say what is done, and what was not if something failed.
    fn work_there(
        &self,
        side: Side,
        folder: PathBuf,
        names: Vec<OsString>,
        words: [&'static str; 2],
        work: impl Fn(&Path, &mut device::GoOn) -> std::io::Result<device::Failed> + Send + 'static,
    ) {
        let [doing, not_done] = words;
        self.view(side)
            .show_message(&format!("{doing}\u{2026} (Esc stops)"));
        let stop = Arc::new(AtomicBool::new(false));
        self.deleting.borrow_mut().push((stop.clone(), side));
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("work-there".to_owned())
            .spawn(move || {
                let mut failed = Vec::new();
                let (mut before, mut told) = (0, Instant::now());
                for name in &names {
                    let mut last = 0;
                    let done = work(&folder.join(name), &mut |count| {
                        last = count;
                        if told.elapsed() >= Duration::from_millis(300) {
                            told = Instant::now();
                            // SAFETY: carries no pointers.
                            let _ = unsafe {
                                PostMessageW(
                                    Some(HWND(target as *mut _)),
                                    WM_APP_DELETING,
                                    WPARAM((before + count) as usize),
                                    LPARAM(1),
                                )
                            };
                        }
                        !stop.load(Ordering::Relaxed)
                    });
                    before += last.max(1);
                    match done {
                        Ok(more) => failed.extend(more),
                        Err(_) if stop.load(Ordering::Relaxed) => break,
                        Err(error) => {
                            let gone = ferrum_core::remote::sftp::carry::is_lost(&error);
                            failed.push((folder.join(name), error));
                            // The others would not fare better.
                            if gone {
                                break;
                            }
                        }
                    }
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
                // Tells the window that this one has ended.
                stop.store(true, Ordering::Relaxed);
                let failed: Vec<String> = failed
                    .iter()
                    .map(|(path, error)| {
                        let path = path.strip_prefix(&folder).unwrap_or(path);
                        format!("{}: {error}", path.shown())
                    })
                    .collect();
                let raw = Box::into_raw(Box::new((folder, names)));
                // SAFETY: on success the main window takes ownership of the
                // box; on failure it is reclaimed here.
                unsafe {
                    let main = Some(HWND(target as *mut _));
                    if PostMessageW(main, WM_APP_DELETED, WPARAM(0), LPARAM(raw as isize)).is_err()
                    {
                        drop(Box::from_raw(raw));
                    }
                }
                if !failed.is_empty() {
                    let more = failed.len().saturating_sub(10);
                    let mut lines = failed[..failed.len() - more].join("\n");
                    if more > 0 {
                        lines.push_str(&format!("\nand {more} more"));
                    }
                    post_error(target, format!("{not_done}:\n{lines}"));
                }
            });
        if let Err(error) = started {
            self.stop_deleting(false);
            self.restore_status(side);
            self.warn(&format!("{not_done}:\n{error}"));
        }
    }

    /// Alt+Enter: the properties of the marked files, in Windows' own window or
    /// for a server in ours.
    pub(super) fn show_properties(&self, side: Side) {
        let nav = self.nav.try_borrow().ok();
        let Some(chosen) = nav.and_then(|nav| nav.panel(side).summary(&self.separator)) else {
            return beep();
        };
        let (folder, names, rights) = (chosen.folder, chosen.names, chosen.rights);
        let modified = chosen.modified.map(crate::ui::format::date_time);
        if !device::is_on(&folder) {
            if let Err(error) = shell_items::properties(self.hwnd, &folder, &names) {
                self.warn(&format!(
                    "Windows cannot show the properties:\n{}",
                    error.message()
                ));
            }
            return;
        }
        if rights.len() != names.len() {
            return self.warn("This server does not tell permissions.");
        }
        let what = match &names[..] {
            [name] => device::shown_below(&name.to_string_lossy()),
            names => format!("{} items", names.len()),
        };
        let location = String::from_utf8_lossy(&ferrum_core::remote::servers::remote_path(&folder))
            .into_owned();
        let about = properties::About {
            what: &what,
            location: &location,
            size: &chosen.size,
            modified: &modified.unwrap_or_default(),
            rights: &rights,
            folders: chosen.folders,
            folder: &folder,
        };
        let Some((modes, below)) = properties::open(self.hwnd, &about) else {
            return;
        };
        let work =
            move |path: &Path, go_on: &mut device::GoOn| device::permit(path, modes, below, go_on);
        let not_done = match modes.has_owner() && !device::is_as_root(&folder) {
            true => {
                "Not everything was changed. Usually only root may give files to another user: \
                 Remote > Work as root opens this folder as root"
            }
            false => "Not everything was changed",
        };
        let words = ["Changing properties", not_done];
        self.work_there(side, folder, names, words, work);
    }

    /// Why nothing can be deleted from an archive, if so.
    fn cannot_delete_in(&self, archive: &Path) -> Option<&'static str> {
        use ferrum_core::archive::Format;
        match Format::of(archive.file_name()?) {
            Some(Format::Zip) => None,
            Some(Format::Rar) if self.archives.rar().is_some() => None,
            Some(Format::Rar) => Some(transfer::NEEDS_RAR),
            _ => Some("Files can only be deleted from ZIP and RAR archives."),
        }
    }

    /// The same in an archive, where the Recycle Bin is no help.
    fn delete_in_archive(&self, folder: PathBuf, names: Vec<OsString>) {
        let started = transfer::delete(
            self.hwnd,
            &self.separator,
            folder,
            names,
            self.archives.clone(),
        );
        if let Err(error) = started {
            self.warn(&format!("Cannot delete:\n{}", error.message()));
        }
    }
}
