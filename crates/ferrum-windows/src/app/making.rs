//! New folders and files, and new names.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ferrum_core::jobs::fileops::{self, NewFolder};
use ferrum_core::jobs::plan::Operation;
use ferrum_core::jobs::rename::{self, Typed};
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::{Row, Side};

use super::{App, on_time};
use crate::app::prompts::expand_environment;
use crate::window::multi_rename;
use crate::window::new_folder;
use crate::window::transfer::Sources;

impl App {
    /// F7: asks for a name, makes the folder (and any missing parents) and
    /// puts the cursor on it. Placeholders can make several.
    pub(super) fn new_folder(&self, side: Side) {
        let asked = self.nav.try_borrow().ok().and_then(|nav| {
            let panel = nav.panel(side);
            let current = panel.location()?.to_path_buf();
            let entry = match panel.row(panel.cursor()) {
                Some(Row::Entry { entry, .. }) => Some(entry),
                _ => None,
            };
            let name = entry.map(|entry| entry.path());
            let under = rename::Item {
                // Without a name it only says which folder this is.
                path: current.join(name.as_deref().unwrap_or(Path::new("x"))),
                is_folder: entry.is_some_and(|entry| entry.is_dir()),
                size: entry.map_or(0, |entry| entry.size()),
                // The date of a new folder is today.
                modified: Some(SystemTime::now()),
            };
            Some((current, name, under))
        });
        let Some((current, name, under)) = asked else {
            return self.warn("This panel shows no folder.");
        };
        let check = |typed: &str| -> std::result::Result<Vec<NewFolder>, String> {
            let names = rename::folder_names(typed, &under, name.is_some(), multi_rename::CLOCK)?;
            let made = names.iter();
            made.map(|name| match device::abilities(&current).like_unix {
                // `%` is an ordinary character there.
                true => on_time(&current, name, fileops::new_folder),
                false => fileops::new_folder(&current, &expand_environment(name)),
            })
            .collect()
        };
        let offered = name.as_deref().unwrap_or(Path::new("")).to_string_lossy();
        let before = self.prefs.borrow().new_folders.clone();
        let Some((typed, made)) = new_folder::ask(self.hwnd, &offered, &before, &check) else {
            return;
        };
        Typed::remember(&mut self.prefs.borrow_mut().new_folders, &typed);
        let failed = made.iter().find_map(|folder| {
            let made = match device::is_on(&folder.path) {
                true if device::abilities(&folder.path).far => {
                    on_time(&folder.path, "", |path, _| {
                        device::make_folders(path).map_err(|error| error.to_string())
                    })
                    .map_err(std::io::Error::other)
                }
                true => device::make_folders(&folder.path),
                false => std::fs::create_dir_all(&folder.path),
            };
            let error = made.err()?;
            Some(format!("Cannot create {}:\n{error}", folder.path.shown()))
        });
        if let Some(focus) = made.into_iter().find_map(|folder| folder.focus) {
            self.edit_model(|nav| nav.reload_with_focus(side, focus));
        }
        if let Some(failed) = failed {
            self.warn(&failed);
        }
    }

    /// Shift+F4: makes an empty file and puts the cursor on it.
    pub(super) fn new_file(&self, side: Side) {
        let nav = self.nav.try_borrow();
        let current = nav
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let Some(current) = current else {
            return self.warn("This panel shows no folder.");
        };
        let check = |typed: &str| match device::abilities(&current).far {
            true => on_time(&current, typed, fileops::new_file),
            false => fileops::new_file(&current, typed),
        };
        let Some(file) = new_folder::ask_file(self.hwnd, &check) else {
            return;
        };
        let make = |path: &Path, _: &str| {
            let made = match device::is_on(path) {
                true => device::write(path, 0, None, &mut std::io::Cursor::new([0u8; 0])),
                false => std::fs::File::create_new(path).map(drop),
            };
            made.map_err(|error| error.to_string())
        };
        let made = match device::abilities(&file.path).far {
            true => on_time(&file.path, "", make),
            false => make(&file.path, ""),
        };
        if let Err(error) = made {
            return self.warn(&format!("Cannot create {}:\n{error}", file.path.shown()));
        }
        if let Some(focus) = file.focus {
            self.edit_model(|nav| nav.reload_with_focus(side, focus));
        }
    }

    /// Checks a typed new name. `None` when the name did not change.
    pub(super) fn check_rename(
        &self,
        typed: &str,
    ) -> std::result::Result<Option<(Sources, PathBuf)>, String> {
        let Some((folder, name)) = self.renaming.borrow().clone() else {
            return Ok(None);
        };
        let Some(new) = fileops::new_name(&folder, &name, typed)? else {
            return Ok(None);
        };
        let to = new.path;
        let there = || match device::is_on(&to) {
            // Unsure is no: the rename itself replaces nothing.
            true if device::abilities(&to).far => {
                on_time(&to, "", |to, _| Ok(matches!(device::stat(to), Ok(Some(_)))))
                    .unwrap_or(false)
            }
            true => device::exists(&to),
            false => std::fs::symlink_metadata(&to).is_ok(),
        };
        if !new.recased && there() {
            return Err(format!("{} already exists.", new.name));
        }
        let sources = Sources {
            operation: Operation::Move,
            folder,
            names: vec![name],
            incomplete: false,
            unpacking: None,
            packing: None,
            count: None,
            folders: Vec::new(),
        };
        Ok(Some((sources, to)))
    }
}
