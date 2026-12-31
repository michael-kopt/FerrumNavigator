//! The line for typing below a panel, and the path that can be edited.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use ferrum_core::jobs::plan::Destination;
use ferrum_core::panel::location;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::{BranchOptions, Command, Panel, Row, Side, TabTag};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONWARNING;
use windows::core::HSTRING;

use super::{App, PromptKind, beep};
use crate::files::probe;
use crate::window::transfer;

/// Expands `%NAME%` environment variables; text without any is unchanged.
pub fn expand_environment(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let source = HSTRING::from(text);
    // SAFETY: `source` is NUL-terminated; the first call asks for the size,
    // the second fills a buffer of that size.
    unsafe {
        let needed = ExpandEnvironmentStringsW(&source, None) as usize;
        if needed == 0 {
            return text.to_owned();
        }
        let mut buffer = vec![0u16; needed];
        let written = ExpandEnvironmentStringsW(&source, Some(&mut buffer)) as usize;
        if written == 0 || written > buffer.len() {
            return text.to_owned();
        }
        String::from_utf16_lossy(&buffer[..written - 1])
    }
}

impl App {
    pub(super) fn open_prompt(&self, side: Side, kind: PromptKind) {
        // Only one prompt at a time: close the other one as if focus left it.
        if let Some((_, open)) = self.prompt.get() {
            self.close_prompt(open == PromptKind::Filter, false);
        }
        self.execute(Command::Activate(side));
        if kind == PromptKind::Rename {
            let item = self.nav.try_borrow().ok().and_then(|nav| {
                let panel = nav.panel(side);
                // In a branch view the file has a folder of its own.
                let path = panel.location()?.join(panel.cursor_name()?);
                Some((
                    path.parent()?.to_path_buf(),
                    path.file_name()?.to_os_string(),
                ))
            });
            if item.is_none() {
                beep();
                return;
            }
            *self.renaming.borrow_mut() = item;
        }
        let current = |f: &dyn Fn(&Panel) -> Option<String>| {
            self.nav
                .try_borrow()
                .ok()
                .and_then(|nav| f(nav.panel(side)))
                .unwrap_or_default()
        };
        let view = self.view(side);
        self.prompt.set(Some((side, kind)));
        match kind {
            PromptKind::Path => {
                view.show_path_edit(&current(&|panel| panel.location().map(|p| p.shown())))
            }
            PromptKind::Filter => view.show_prompt(
                "Filter:",
                &current(&|panel| {
                    let typed = panel.filter().filter(|filter| filter.is_typed())?;
                    Some(typed.text().to_owned())
                }),
            ),
            PromptKind::Branch => {
                view.show_prompt("Levels|skip:", &self.prefs.borrow().branch);
            }
            PromptKind::TabName => {
                let index = self.naming.get();
                let name = self.nav.try_borrow().ok().and_then(|nav| {
                    let folder = nav.tab_location(side, index)?;
                    let folder = folder.file_name().unwrap_or(folder.as_os_str());
                    let given = nav.tab_tag(side, index).name;
                    Some(given.unwrap_or_else(|| folder.to_string_lossy().into_owned()))
                });
                view.show_prompt("Tab name:", &name.unwrap_or_default());
            }
            PromptKind::Mark => view.show_prompt("Mark:", &self.last_mask.borrow()),
            PromptKind::Unmark => view.show_prompt("Unmark:", &self.last_mask.borrow()),
            PromptKind::Rename => {
                let item = self.renaming.borrow().clone();
                if let Some((folder, name)) = item {
                    view.show_prompt("Rename:", &name.to_string_lossy());
                    let path = folder.join(&name);
                    let is_folder = match device::is_on(&path) {
                        // The panel knows it, without asking the server.
                        true if device::abilities(&path).far => {
                            let nav = self.nav.try_borrow();
                            nav.is_ok_and(|nav| {
                                let panel = nav.panel(side);
                                let row = panel.row(panel.cursor());
                                matches!(row, Some(Row::Entry { entry, .. }) if entry.is_dir())
                            })
                        }
                        true => matches!(device::stat(&path), Ok(Some(entry)) if entry.is_dir()),
                        false => path.is_dir(),
                    };
                    if !is_folder {
                        // Typing replaces the name and keeps the extension.
                        let stem = Path::new(&name).file_stem().unwrap_or(&name);
                        view.select_prompt(stem.encode_wide().count());
                    }
                }
            }
        }
    }

    /// Closes the open prompt. A filter applies as it is typed, so accepting
    /// keeps it and cancelling removes it; a mask applies on accept only; a
    /// path that does not exist keeps the edit open.
    /// `restore_focus` is false while focus is already moving elsewhere.
    pub(super) fn close_prompt(&self, accept: bool, restore_focus: bool) {
        let Some((side, kind)) = self.prompt.get() else {
            return;
        };
        let view = self.view(side);
        let mut go_to = None;
        if kind == PromptKind::Path && accept {
            match self.resolve_typed_path(side, &view.path_text()) {
                Some(target) => go_to = Some(target),
                None if restore_focus => {
                    // Not found: say so and let the user correct it.
                    // SAFETY: plays the default system sound.
                    let _ = unsafe { MessageBeep(MB_ICONWARNING) };
                    return;
                }
                None => {}
            }
        }
        let mut rename = None;
        if kind == PromptKind::Rename && accept {
            match self.check_rename(&view.prompt_text()) {
                Ok(checked) => rename = checked,
                Err(message) if restore_focus => {
                    self.prompt_held.set(true);
                    self.warn(&message);
                    self.prompt_held.set(false);
                    // SAFETY: focuses the live prompt edit again.
                    let _ = unsafe { SetFocus(Some(view.prompt)) };
                    return;
                }
                Err(_) => {}
            }
        }
        let mut branch = None;
        if kind == PromptKind::Branch && accept {
            match BranchOptions::parse(&view.prompt_text()) {
                Ok(options) => branch = Some(options),
                Err(message) if restore_focus => {
                    self.prompt_held.set(true);
                    self.warn(&message);
                    self.prompt_held.set(false);
                    // SAFETY: focuses the live prompt edit again.
                    let _ = unsafe { SetFocus(Some(view.prompt)) };
                    return;
                }
                Err(_) => {}
            }
        }
        self.prompt.set(None);
        let text = view.prompt_text();
        if restore_focus {
            // Focus first: hiding a focused window would strand the keyboard.
            // SAFETY: moves focus to a live list of this thread.
            let _ = unsafe { SetFocus(Some(view.list)) };
        }
        match kind {
            PromptKind::Path => view.hide_path_edit(),
            _ => view.hide_prompt(),
        }
        match (kind, accept) {
            (PromptKind::Path, _) => {
                if let Some((path, focus)) = go_to {
                    self.edit_model(|nav| nav.navigate(side, path, focus));
                }
            }
            (PromptKind::Branch, _) => {
                if let Some(options) = branch {
                    options
                        .text()
                        .clone_into(&mut self.prefs.borrow_mut().branch);
                    self.edit_model(|nav| nav.show_branch(options));
                }
            }
            (PromptKind::Filter, true) => {}
            (PromptKind::Filter, false) => self.edit_model(|nav| nav.set_filter("")),
            (PromptKind::Mark | PromptKind::Unmark, true) => {
                *self.last_mask.borrow_mut() = text.clone();
                let mark = kind == PromptKind::Mark;
                self.edit_model(|nav| nav.mark_by_mask(&text, mark));
            }
            (PromptKind::Mark | PromptKind::Unmark, false) => {}
            (PromptKind::TabName, true) => {
                let index = self.naming.get();
                let name = text.trim();
                self.edit_model(|nav| {
                    // The folder's own name keeps following the folder.
                    let plain = nav
                        .tab_location(side, index)
                        .and_then(Path::file_name)
                        .is_some_and(|folder| folder == name);
                    let tag = TabTag {
                        name: (!name.is_empty() && !plain).then(|| name.to_owned()),
                        ..nav.tab_tag(side, index)
                    };
                    nav.set_tab_tag(side, index, tag)
                });
            }
            (PromptKind::TabName, false) => {}
            (PromptKind::Rename, _) => {
                if let Some((sources, to)) = rename
                    && let Err(error) =
                        transfer::start(self.hwnd, &self.separator, sources, Destination::As(to))
                {
                    self.warn(&format!("Cannot rename:\n{}", error.message()));
                }
            }
        }
    }

    /// Where a typed location leads: a folder, or a file's folder with the
    /// cursor on the file. `None` when nothing is there. Environment
    /// variables such as `%USERPROFILE%` are expanded. A place that does not
    /// answer is taken for a folder: the panel then waits for it.
    fn resolve_typed_path(&self, side: Side, typed: &str) -> Option<(PathBuf, Option<OsString>)> {
        let typed = expand_environment(typed);
        let current = self
            .nav
            .try_borrow()
            .ok()
            .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
        let path = location::resolve_input(current.as_deref(), &typed)?;
        let asked = path.clone();
        let is_file = probe::in_time(move || {
            if ferrum_core::archive::locate(&asked).is_some() {
                return Some(false);
            }
            if device::is_on(&asked) {
                return match device::stat(&asked) {
                    Ok(found) => found.map(|entry| !entry.is_dir()),
                    // The panel signs in, and says what is wrong.
                    Err(_) if device::abilities(&asked).far => Some(false),
                    Err(_) => None,
                };
            }
            std::fs::metadata(&asked).ok().map(|found| !found.is_dir())
        });
        if is_file.unwrap_or(Some(false))? {
            let name = path.file_name()?.to_os_string();
            Some((path.parent()?.to_path_buf(), Some(name)))
        } else {
            Some((path, None))
        }
    }

    /// The quick filter follows the text as it is typed.
    pub(super) fn on_prompt_changed(&self) {
        if let Some((side, PromptKind::Filter)) = self.prompt.get() {
            let text = self.view(side).prompt_text();
            self.edit_model(|nav| nav.set_filter(&text));
        }
    }
}
