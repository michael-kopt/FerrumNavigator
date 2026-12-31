//! Copying, moving, packing and unpacking: what goes where, and what the panels show after it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};

use ferrum_core::Enumerator;
use ferrum_core::jobs::journal::Interrupted;
use ferrum_core::jobs::plan::{self, Operation};
use ferrum_core::jobs::rename_job::{self, Renamed, Work};
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::tuning;
use ferrum_core::{Effects, Side};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, KillTimer, SetTimer};

use super::{App, TRANSFER_TIMER, beep};
use crate::app::drop_target::Dropped;
use crate::files::copy_ops::WindowsOps;
use crate::ui::dialogs::Weight;
use crate::window::transfer::{self, Finished, IntoArchive, Sources, Unpacking as FromArchive};

impl App {
    /// Shows how far the background transfers are, as long as there are any.
    pub(super) fn show_transfers(&self) {
        if self.transfers.refresh() {
            // SAFETY: starts or ends a timer of a live window.
            unsafe {
                if self.transfers.shown() {
                    SetTimer(
                        Some(self.hwnd),
                        TRANSFER_TIMER,
                        tuning::numbers().background_update_ms as u32,
                        None,
                    );
                } else {
                    let _ = KillTimer(Some(self.hwnd), TRANSFER_TIMER);
                }
            }
            self.layout();
        }
    }

    /// For transfers out of archives; `whole` when the sources are archives.
    pub(super) fn unpacking(&self, whole: bool) -> FromArchive {
        let prefs = self.prefs.borrow();
        FromArchive {
            archives: self.archives.clone(),
            whole,
            ask_bytes: prefs.unpack_ask_gb.saturating_mul(1 << 30),
            ask_files: prefs.unpack_ask_files,
        }
    }

    /// Alt+F9: asks where to unpack the marked archives, the one under the
    /// cursor, or the one the panel is in.
    pub(super) fn unpack_archives(&self, side: Side) {
        let asked = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let location = panel.location()?;
            let (folder, names) = match self.archives.archive_of(location) {
                Some(archive) => {
                    let name = archive.file_name()?.to_owned();
                    (archive.parent()?.to_path_buf(), vec![name])
                }
                None => (location.to_path_buf(), panel.target_names()),
            };
            Some((
                Sources {
                    operation: Operation::Copy,
                    folder,
                    names,
                    incomplete: panel.incomplete(),
                    unpacking: Some(self.unpacking(true)),
                    packing: None,
                    count: Some(panel.target_count()),
                    folders: Vec::new(),
                },
                nav.unpack_target(side),
            ))
        });
        let Some((sources, other)) = asked else {
            beep();
            return;
        };
        // The plan names those that are none.
        let any = |name: &OsString| {
            Path::new(name)
                .file_name()
                .is_some_and(ferrum_core::archive::is_archive_name)
        };
        if !sources.names.iter().any(any) {
            self.warn(
                "Put the cursor on an archive (ZIP, 7z, RAR or TAR), or mark some, to unpack.",
            );
            return;
        }
        let suggested = transfer::into_folder(other.as_deref().unwrap_or(&sources.folder));
        self.ask_transfer(sources, &suggested);
    }

    /// Alt+F5: asks for the archive to pack the marked files, or the cursor
    /// file, into.
    pub(super) fn pack_files(&self, side: Side) {
        let asked = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let folder = panel.location()?.to_path_buf();
            let names = panel.target_names();
            let name = transfer::archive_name(&folder, &names);
            let to = nav.unpack_target(side);
            let to = to.as_ref().unwrap_or(&folder).join(&name).shown();
            let sources = Sources {
                operation: Operation::Copy,
                folder,
                names,
                incomplete: panel.incomplete(),
                unpacking: None,
                packing: Some(IntoArchive {
                    archives: self.archives.clone(),
                    name: Some(name),
                }),
                count: Some(panel.target_count()),
                folders: Vec::new(),
            };
            (!sources.names.is_empty()).then_some((sources, to))
        });
        match asked {
            Some((sources, to)) => self.ask_transfer(sources, &to),
            None => beep(),
        }
    }

    /// F5 and F6: asks where the marked files, or the cursor file, go. The
    /// other panel's folder is suggested.
    pub(super) fn transfer(&self, side: Side, operation: Operation) {
        let Some((sources, other)) = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let packs = !panel.in_archive();
            let sources = Sources {
                operation,
                folder: panel.location()?.to_path_buf(),
                names: panel.target_names(),
                incomplete: panel.incomplete(),
                unpacking: panel.in_archive().then(|| self.unpacking(false)),
                packing: packs.then(|| IntoArchive {
                    archives: self.archives.clone(),
                    name: None,
                }),
                count: Some(panel.target_count()),
                folders: match nav.panel(side.other()) {
                    other if operation == Operation::Copy && packs && !other.in_archive() => {
                        other.marked_folders()
                    }
                    _ => Vec::new(),
                },
            };
            let target = nav.transfer_target(side);
            (!sources.names.is_empty()).then_some((sources, target))
        }) else {
            beep();
            return;
        };
        let suggested = transfer::suggestion(&sources, other.as_deref());
        self.ask_transfer(sources, &suggested);
    }

    fn ask_transfer(&self, sources: Sources, suggested: &str) {
        if let Some(unpacking) = &sources.unpacking {
            let inside = self.archives.archive_of(&sources.folder);
            let mut names = sources.names.iter().map(OsString::as_os_str);
            let missing = match inside.as_ref().and_then(|archive| archive.file_name()) {
                Some(name) if !unpacking.whole => self.archives.needs_unrar(name),
                _ => names.any(|name| self.archives.needs_unrar(name)),
            };
            if missing {
                return self.warn(ferrum_core::archive::rar::NEEDS_UNRAR);
            }
        }
        let settings = self.prefs.borrow().copy.clone();
        if let Err(error) = transfer::ask(self.hwnd, &self.separator, sources, suggested, &settings)
        {
            self.warn(&format!("Cannot open the window:\n{}", error.message()));
        }
    }

    /// Files were dropped on a panel: asks as F5 or F6 would.
    pub(super) fn on_dropped(&self, dropped: Dropped) {
        let Some((folder, names)) = plan::common_folder(&dropped.paths) else {
            self.warn(
                "These files cannot be copied together. Drop those of one drive at a time, and \
                 for a whole drive open it and choose its contents.",
            );
            return;
        };
        let sources = Sources {
            operation: dropped.operation,
            names,
            folder,
            incomplete: false,
            unpacking: None,
            packing: Some(IntoArchive {
                archives: self.archives.clone(),
                name: None,
            }),
            count: None,
            folders: Vec::new(),
        };
        self.ask_transfer(sources, &transfer::into_folder(&dropped.target));
    }

    /// Where a drop at a screen point goes: the folder row under it, or the
    /// panel's folder.
    pub(super) fn drop_folder(&self, side: Side, mut at: POINT) -> Option<PathBuf> {
        let view = self.view(side);
        // SAFETY: converts a point for a live list.
        let _ = unsafe { ScreenToClient(view.list, &mut at) };
        let row = view.hit_row(at.x, at.y);
        let nav = self.nav.try_borrow().ok()?;
        nav.panel(side).drop_folder(row)
    }

    /// Tells about jobs that a crash cut short. Nothing is continued; only
    /// their temporary files are deleted, and only on a yes.
    pub(super) fn explain_interrupted(&self, jobs: Vec<Interrupted>) {
        for job in jobs {
            let renamed = job.renamed(&WindowsOps);
            let text = job.text(&renamed, crate::ui::format::date_time);
            // What is on a server can only be looked at when it is connected.
            if renamed.first().is_some_and(|one| !device::is_on(&one.to)) {
                self.offer_old_names(job, &text, &renamed);
                continue;
            }
            let question = transfer::temporary_question(&job);
            let delete = if question.is_empty() {
                self.warn(&text);
                false
            } else {
                self.confirm(&format!("{text}{question}"), Weight::Think)
            };
            let failed: String = job
                .dismiss(delete)
                .iter()
                .map(|(path, error)| format!("\n{}: {error}", path.shown()))
                .collect();
            if !failed.is_empty() {
                self.warn(&format!("Could not delete:{failed}"));
            }
        }
    }

    /// After a multi-rename that was cut short.
    fn offer_old_names(&self, job: Interrupted, text: &str, renamed: &[Renamed]) {
        let question = format!("{text}\n\nGive these items their old names back?");
        if self.confirm(&question, Weight::Think) {
            let root = renamed[0].from.parent().unwrap_or(Path::new(""));
            let outcome = rename_job::run(
                &Work::undo(renamed),
                &WindowsOps,
                transfer::records().as_deref(),
                root,
                &AtomicBool::new(false),
                &AtomicUsize::new(0),
            );
            if !outcome.is_clean() {
                // The record stays, so that this is asked again next time.
                self.warn(&outcome.text());
                return;
            }
        }
        job.dismiss(false);
    }

    /// A job ended: shows its result in the panels, or finishes exiting.
    pub(super) fn on_transferred(&self, finished: Finished) {
        if self.closing.get() {
            if !transfer::running() {
                // SAFETY: destroys this thread's main window.
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
            return;
        }
        if let Some(left) = &finished.left {
            for side in [Side::Left, Side::Right] {
                self.edit_model(|nav| match nav.panel(side).location() {
                    Some(place) if place == finished.folder => {
                        nav.navigate(side, left.clone(), None)
                    }
                    _ => Effects::default(),
                });
            }
        }
        let focus = finished.renamed.as_deref();
        self.edit_model(|nav| nav.refresh_folder(&finished.folder, &finished.done, focus));
        if finished.target != finished.folder {
            self.edit_model(|nav| nav.refresh_folder(&finished.target, &[], None));
        }
        // Other folders of an archive that was written, and the one it is in.
        if let Some(archive) = self.archives.archive_of(&finished.target) {
            let shown = |side| {
                let nav = self.nav.try_borrow().ok()?;
                let place = nav.panel(side).location()?.to_path_buf();
                let same = self.archives.archive_of(&place).as_ref() == Some(&archive);
                (place != finished.target && (same || archive.parent() == Some(&place)))
                    .then_some(place)
            };
            for place in [Side::Left, Side::Right].into_iter().filter_map(shown) {
                self.edit_model(|nav| nav.refresh_folder(&place, &[], None));
            }
        }
        // A rename adds nothing but the new name.
        let added = finished
            .renamed
            .is_none()
            .then_some(finished.target.as_path());
        self.edit_model(|nav| {
            nav.refresh_branches(
                &finished.folder,
                &finished.names,
                &finished.done,
                added,
                focus,
            )
        });
    }

    /// Closing with a job running asks, then waits for it to stop cleanly.
    /// Returns true when the window may go now.
    pub(super) fn may_close(&self) -> bool {
        if !transfer::running() {
            return true;
        }
        let stop = self.confirm(
            "Files are still being copied or moved. Stop and exit?\n\nWhat is finished stays.",
            Weight::Careful,
        );
        if stop && !transfer::running() {
            return true;
        }
        if stop {
            self.closing.set(true);
            transfer::cancel_all();
        }
        false
    }
}
