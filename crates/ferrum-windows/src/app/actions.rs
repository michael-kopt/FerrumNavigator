//! Keys and actions: what each of them starts.

use std::path::Path;
use std::time::{Duration, Instant};

use ferrum_core::jobs::plan::Operation;
use ferrum_core::keymap::{Action, Chord};
use ferrum_core::panel::requests;
use ferrum_core::remote::device;
use ferrum_core::{Command, Navigator, Side};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VIRTUAL_KEY, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_MENU,
    VK_NEXT, VK_PRIOR, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

use super::{App, PromptKind, beep};
use crate::app::quick::quick_has_focus;
use crate::files::shell_ops::DeleteMode;
use crate::remote::connected;
use crate::remote::containers;
use crate::window::containers_window;
use crate::window::find;
use crate::window::multi_rename;
use crate::window::sync_window;

/// The key with the modifiers held in the current message.
pub(super) fn pressed(key: VIRTUAL_KEY) -> Chord {
    // SAFETY: reads the keyboard state of the current message.
    let held = |vk: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(vk.0)) } < 0;
    Chord {
        key: key.0,
        ctrl: held(VK_CONTROL),
        shift: held(VK_SHIFT),
        alt: held(VK_MENU),
    }
}

impl App {
    /// Whether `action` cannot be done where the panel is; says so.
    pub(super) fn refused(&self, side: Side, action: Action) -> bool {
        let nav = self.nav.try_borrow().ok();
        let why = nav.and_then(|nav| nav.panel(side).refusal(action));
        if let Some(why) = &why {
            self.warn(why);
        }
        why.is_some()
    }

    /// Maps a key in a panel list to a command. Returns false when unhandled.
    pub(super) fn on_key(&self, side: Side, key: VIRTUAL_KEY) -> bool {
        let chord = pressed(key);
        let action = self
            .keymap
            .try_borrow()
            .ok()
            .and_then(|map| map.action(chord));
        if let Some(action) = action {
            return self.run_action(side, action);
        }
        if chord.ctrl || chord.shift || chord.alt {
            return false;
        }
        // Fixed keys: list navigation, and Esc to drop a quick filter.
        let page = self.view(side).page_rows();
        let command = match key {
            VK_UP => Command::CursorUp,
            VK_DOWN => Command::CursorDown,
            VK_PRIOR => Command::PageUp(page),
            VK_NEXT => Command::PageDown(page),
            VK_HOME => Command::Home,
            VK_END => Command::End,
            VK_ESCAPE => {
                if self.stop_unpacking() || self.stop_comparing() || self.stop_deleting(true) {
                    return true;
                }
                self.execute(Command::Activate(side));
                let mut stopped = false;
                self.edit_model(|nav| {
                    let effects = nav.stop_scan();
                    stopped = effects.is_some();
                    effects.unwrap_or_default()
                });
                if stopped {
                    return true;
                }
                let filtered = self
                    .nav
                    .try_borrow()
                    .is_ok_and(|nav| nav.panel(side).filter().is_some());
                if !filtered {
                    return false;
                }
                self.edit_model(Navigator::drop_filter);
                return true;
            }
            _ => return false,
        };
        self.execute(Command::Activate(side));
        self.execute(command);
        true
    }

    /// Runs an action for a panel, from a shortcut, the menu or the
    /// function-key bar. Returns false when it did nothing.
    pub(super) fn run_action(&self, side: Side, action: Action) -> bool {
        use Action as A;
        // The menu refuses by itself, also for the right mouse button.
        if action != A::ContextMenu && self.refused(side, action) {
            return true;
        }
        let command = match action {
            A::Open
            | A::GoParent
            | A::ToggleMark
            | A::MarkAll
            | A::UnmarkAll
            | A::Unsorted
            | A::ReverseSort
            | A::Refresh
            | A::SortByName
            | A::SortByExtension
            | A::SortByModified
            | A::SortBySize
            | A::HistoryBack
            | A::HistoryForward
            | A::InvertMarks
            | A::InvertMarksAll
            | A::NewTab
            | A::NextTab
            | A::PreviousTab => match requests::command(action) {
                Some(command) => command,
                None => return false,
            },
            A::SwitchPanel => {
                let quick = self.quick.borrow().as_ref().map(|quick| quick.hwnd);
                let Some(quick) = quick else {
                    self.execute(Command::Activate(side));
                    self.execute(Command::SwitchPanel);
                    return true;
                };
                // To the quick view and back.
                let next = if quick_has_focus(quick) {
                    self.view(side).list
                } else {
                    quick
                };
                // SAFETY: focuses a live window of this thread.
                let _ = unsafe { SetFocus(Some(next)) };
                return true;
            }
            A::QuickView => {
                self.toggle_quick(side);
                return true;
            }
            A::MarkSameExtension
            | A::SaveMarks
            | A::RestoreMarks
            | A::SaveMarksToFile
            | A::LoadMarksFromFile
            | A::ShowAll
            | A::ShowPrograms
            | A::ShowMarked => {
                self.execute(Command::Activate(side));
                self.mark_action(side, action);
                return true;
            }
            A::CopyNames | A::CopyPaths | A::CopyDetails | A::CopyPathDetails => {
                self.copy_names(
                    side,
                    matches!(action, A::CopyPaths | A::CopyPathDetails),
                    matches!(action, A::CopyDetails | A::CopyPathDetails),
                );
                return true;
            }
            A::MarkAndSize => {
                self.size_folder(side);
                Command::ToggleMarkAndAdvance
            }
            A::DuplicateTab
            | A::RenameTab
            | A::LockTab
            | A::LockTabLoosely
            | A::CopyTab
            | A::MoveTabLeft
            | A::MoveTabRight
            | A::SaveTabs
            | A::SaveTabsBoth
            | A::LoadTabs
            | A::ReplaceTabs
            | A::CloseTab
            | A::CloseAllTabs
            | A::CloseDuplicateTabs
            | A::TabList
            | A::BackgroundTransfers => {
                self.execute(Command::Activate(side));
                let index = self.nav.try_borrow().map_or(0, |nav| nav.tabs(side).1);
                self.tab_action(side, index, action);
                return true;
            }
            A::HistoryList => {
                self.show_history_menu(side);
                return true;
            }
            A::QuickFilter => {
                self.open_prompt(side, PromptKind::Filter);
                return true;
            }
            A::EditPath => {
                self.open_prompt(side, PromptKind::Path);
                return true;
            }
            A::MarkByMask => {
                self.open_prompt(side, PromptKind::Mark);
                return true;
            }
            A::UnmarkByMask => {
                self.open_prompt(side, PromptKind::Unmark);
                return true;
            }
            A::DriveLeft => {
                self.show_drive_menu(Side::Left);
                return true;
            }
            A::DriveRight => {
                self.show_drive_menu(Side::Right);
                return true;
            }
            A::SendCommand => {
                self.send_command(side);
                return true;
            }
            A::Containers => {
                // Those of the server that the panel shows.
                let nav = self.nav.try_borrow();
                let server = nav.ok().and_then(|nav| match nav.panel(side).location()? {
                    here if device::is_container(here) => containers::parts(here).1,
                    here if device::is_ssh(here) => device::name_of(here),
                    _ => None,
                });
                if let Some(name) = containers_window::open(self.hwnd, server.as_deref()) {
                    let folder = name.clone();
                    self.connect(side, name, move || containers::connect(&folder));
                }
                return true;
            }
            A::AsRoot => {
                self.work_as_root(side);
                return true;
            }
            A::NewConnection | A::Connections => {
                self.show_connections(side, action == A::NewConnection);
                return true;
            }
            A::Terminal => {
                self.open_terminal(side);
                return true;
            }
            A::Exit => {
                // SAFETY: posts to the live main window.
                let _ = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                return true;
            }
            A::View => {
                self.view_file(side);
                return true;
            }
            A::Edit | A::EditExternally => {
                self.edit_file(side, action == A::EditExternally);
                return true;
            }
            A::Permissions => {
                self.show_properties(side);
                return true;
            }
            A::ContextMenu => {
                self.show_context_menu(side, None);
                return true;
            }
            A::FindFiles => {
                let folder = self
                    .nav
                    .try_borrow()
                    .ok()
                    .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
                find::open(folder.as_deref(), &self.separator, self.hwnd);
                return true;
            }
            A::NewFolder => {
                self.new_folder(side);
                return true;
            }
            A::NewFile => {
                self.new_file(side);
                return true;
            }
            A::CopyServerPath => {
                let chosen = self.nav.try_borrow().ok().and_then(|nav| {
                    let panel = nav.panel(side);
                    Some((panel.location()?.to_path_buf(), panel.target_names()))
                });
                match chosen.filter(|(folder, _)| device::abilities(folder).far) {
                    Some((folder, names)) => self.copy_server_paths(side, &folder, &names),
                    None => self.warn("This panel does not show a server."),
                }
                return true;
            }
            A::Disconnect => {
                let places = connected::all();
                if places.is_empty() {
                    self.warn("There is no connection to a server or container.");
                    return true;
                }
                let nav = self.nav.try_borrow();
                let here = nav
                    .ok()
                    .and_then(|nav| nav.panel(side).location().map(Path::to_path_buf));
                self.disconnect(connected::choose(self.hwnd, &places, here.as_deref()));
                return true;
            }
            A::Delete => {
                self.delete_targets(side, DeleteMode::Recycle);
                return true;
            }
            A::DeletePermanently => {
                self.delete_targets(side, DeleteMode::Permanent);
                return true;
            }
            A::Pack => {
                self.pack_files(side);
                return true;
            }
            A::Compare | A::CompareContents | A::CompareHideSame => {
                let hide_same = action == A::CompareHideSame;
                self.compare_panels(side, action == A::CompareContents, hide_same);
                return true;
            }
            A::Settings => {
                self.show_settings();
                return true;
            }
            A::Synchronize => {
                let start = self.nav.try_borrow().ok().map(|nav| {
                    let prefs = self.prefs.borrow();
                    sync_window::Start {
                        folders: [Side::Left, Side::Right].map(|side| {
                            let location = nav.panel(side).location();
                            location.map(Path::to_path_buf).unwrap_or_default()
                        }),
                        marked: [Side::Left, Side::Right]
                            .into_iter()
                            .flat_map(|side| nav.panel(side).marked_in_folder())
                            .collect(),
                        tolerance: Duration::from_secs(prefs.compare_seconds),
                        separator: &self.separator,
                        masks: prefs.sync_masks.clone(),
                        memory: self.settings.borrow().folder().join("sync"),
                        archives: self.archives.clone(),
                    }
                });
                if let Some(start) = start {
                    sync_window::open(start, self.hwnd);
                }
                return true;
            }
            A::Unpack => {
                self.unpack_archives(side);
                return true;
            }
            A::Copy => {
                self.transfer(side, Operation::Copy);
                return true;
            }
            A::Move => {
                self.transfer(side, Operation::Move);
                return true;
            }
            A::BranchView => {
                self.execute(Command::Activate(side));
                let options = self.branch_options();
                self.edit_model(|nav| nav.toggle_branch(options));
                return true;
            }
            A::BranchOptions => {
                self.open_prompt(side, PromptKind::Branch);
                return true;
            }
            A::MultiRename => {
                let asked = self.nav.try_borrow().ok().and_then(|nav| {
                    let panel = nav.panel(side);
                    Some((panel.location()?.to_path_buf(), panel.rename_items()))
                });
                match asked {
                    Some((root, items)) if !items.is_empty() => {
                        let (presets, typed) = {
                            let prefs = self.prefs.borrow();
                            (prefs.rename_presets.clone(), prefs.rename_typed.clone())
                        };
                        multi_rename::open(
                            self.hwnd,
                            &self.separator,
                            root,
                            items,
                            (presets, typed),
                        );
                    }
                    _ => beep(),
                }
                return true;
            }
            A::Rename => {
                self.open_prompt(side, PromptKind::Rename);
                return true;
            }
        };
        self.execute(Command::Activate(side));
        self.execute(command);
        true
    }

    /// Type-ahead: printable characters typed within a second of each other
    /// form a prefix; repeating one letter cycles through its matches.
    pub(super) fn on_char(&self, side: Side, ch: char) {
        let typed = self.type_ahead.borrow_mut().typed(ch, Instant::now());
        let (prefix, next) = typed;
        self.execute(Command::Activate(side));
        self.edit_model(|nav| nav.jump_to_prefix(&prefix, next));
    }
}
