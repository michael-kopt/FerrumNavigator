//! The tabs of the panels: their menu, their files, and which are there at the start.

use std::path::{Path, PathBuf};

use ferrum_core::keymap::Action;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::settings::{SavedTab, TabFile};
use ferrum_core::{Command, Side, TabLock, TabState, TabTag};
use windows::Win32::Foundation::POINT;
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, PostMessageW, WM_KEYDOWN};

use super::{App, PromptKind, pointer};
use crate::app::chrome;
use crate::app::chrome::{MenuCommand, PopupItem};
use crate::app::panel_view::PanelView;
use crate::files::drives;
use crate::files::probe;
use crate::ui::dialogs::Weight;
use crate::ui::file_dialog;
use crate::window::background;

/// Saved tabs as the model takes them.
pub(super) fn restored_tabs(saved: &[SavedTab]) -> Vec<(TabState, TabTag)> {
    saved
        .iter()
        .filter_map(|tab| {
            let state = TabState {
                // Nobody is root without having asked for it.
                location: Some(existing_location(&device::as_root(&tab.location, false))?),
                sort: tab.sort,
                ..TabState::default()
            };
            Some((state, tab.tag.clone()))
        })
        .collect()
}

pub(super) fn open_tab_at(path: PathBuf) -> (TabState, TabTag) {
    let state = TabState {
        location: Some(path),
        ..TabState::default()
    };
    (state, TabTag::default())
}

/// A saved location that no longer exists falls back to its nearest
/// existing parent. Places on the network are left alone, so that a tab is
/// not lost because a server is off: the panel then says what is wrong.
fn existing_location(path: &Path) -> Option<PathBuf> {
    if drives::is_remote(path) {
        return Some(path.to_path_buf());
    }
    let saved = path.to_path_buf();
    let found = probe::in_time(move || {
        if ferrum_core::archive::locate(&saved).is_some() {
            return Some(saved);
        }
        saved
            .ancestors()
            .find(|p| p.is_dir())
            .map(Path::to_path_buf)
    });
    found.unwrap_or_else(|| Some(path.to_path_buf()))
}

impl App {
    /// The right mouse button on a tab strip: the menu of the tab there, or
    /// of the shown one.
    pub(super) fn show_tab_menu(&self, side: Side) {
        let at = pointer();
        self.execute(Command::Activate(side));
        let Ok(nav) = self.nav.try_borrow() else {
            return;
        };
        let index = self
            .view(side)
            .tab_at(at)
            .unwrap_or_else(|| nav.tabs(side).1);
        let items = chrome::tab_menu(&self.keymap.borrow(), &nav.tab_tag(side, index).lock);
        drop(nav);
        let chosen = self.popup(&items, at);
        if let Some(MenuCommand::Action(action)) =
            chosen.and_then(|id| chrome::command_for(id as u16))
        {
            self.tab_action(side, index, action);
        }
    }

    /// Runs one of the actions on tabs for a given tab.
    pub(super) fn tab_action(&self, side: Side, index: usize, action: Action) {
        use Action as A;
        let (tag, location, count) = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let location = nav.tab_location(side, index).map(Path::to_path_buf);
            (nav.tab_tag(side, index), location, nav.tabs(side).0.len())
        };
        let set_lock = |wanted: TabLock| {
            let same = matches!(
                (&tag.lock, &wanted),
                (TabLock::Folder, TabLock::Folder) | (TabLock::Home(_), TabLock::Home(_))
            );
            let tag = TabTag {
                lock: if same { TabLock::Open } else { wanted },
                ..tag.clone()
            };
            self.edit_model(|nav| nav.set_tab_tag(side, index, tag));
        };
        match action {
            A::DuplicateTab => self.edit_model(|nav| nav.duplicate_tab(side, index)),
            A::RenameTab => {
                self.naming.set(index);
                self.open_prompt(side, PromptKind::TabName);
            }
            A::LockTab => set_lock(TabLock::Folder),
            A::LockTabLoosely => {
                if let Some(home) = location {
                    set_lock(TabLock::Home(home));
                }
            }
            A::MoveTabLeft if index > 0 => {
                self.edit_model(|nav| nav.move_tab(side, index, index - 1));
            }
            A::MoveTabRight => self.edit_model(|nav| nav.move_tab(side, index, index + 1)),
            A::CopyTab => self.edit_model(|nav| nav.copy_tab(side, index)),
            A::SaveTabs | A::SaveTabsBoth => self.save_tabs(side, action == A::SaveTabsBoth),
            A::LoadTabs | A::ReplaceTabs => self.load_tabs(side, action == A::ReplaceTabs),
            A::CloseTab => {
                if count < 2 {
                    return;
                }
                let question = "This tab is locked. Close it anyway?";
                if tag.lock == TabLock::Open || self.confirm(question, Weight::Careful) {
                    self.edit_model(|nav| nav.close_tab(side, index));
                }
            }
            A::CloseAllTabs => self.edit_model(|nav| nav.close_all_tabs(side)),
            A::CloseDuplicateTabs => self.edit_model(|nav| nav.close_duplicate_tabs(side)),
            A::TabList => self.show_tab_list(side),
            A::BackgroundTransfers => background::open(self.hwnd),
            _ => {}
        }
    }

    /// Every tab of a panel with its folder, as a menu under its path bar.
    fn show_tab_list(&self, side: Side) {
        let Ok(nav) = self.nav.try_borrow() else {
            return;
        };
        let (labels, active) = nav.tabs(side);
        let items: Vec<PopupItem> = labels
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let folder = nav.tab_location(side, index);
                let folder = folder.map(|p| p.shown()).unwrap_or_default();
                PopupItem {
                    // Ampersands would turn into mnemonics.
                    text: format!("{label}\t{folder}").replace('&', "&&"),
                    id: index + 1,
                    checked: index == active,
                }
            })
            .collect();
        drop(nav);
        let mut bar = RECT::default();
        // SAFETY: the path bar is a live window; the key preselects the
        // first item, as a menu opened by keyboard should.
        unsafe {
            let _ = GetWindowRect(self.view(side).path, &mut bar);
            let down = WPARAM(VK_DOWN.0.into());
            for _ in 0..=active {
                let _ = PostMessageW(Some(self.hwnd), WM_KEYDOWN, down, LPARAM(0));
            }
        }
        let under = POINT {
            x: bar.left,
            y: bar.bottom,
        };
        if let Some(id) = self.popup(&items, under) {
            self.execute(Command::Activate(side));
            self.execute(Command::SelectTab(id - 1));
        }
    }

    fn save_tabs(&self, side: Side, both: bool) {
        let file = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            if both {
                let panels = [Side::Left, Side::Right].map(|side| nav.tabs_to_save(side));
                TabFile::Both(Box::new(panels))
            } else {
                TabFile::One(nav.tabs_to_save(side))
            }
        };
        let Some(path) = file_dialog::ask_tab_file(self.hwnd, true) else {
            return;
        };
        if let Err(error) = std::fs::write(&path, file.to_text()) {
            self.warn(&format!("Cannot save the tabs:\n{error}"));
        }
    }

    fn load_tabs(&self, side: Side, replace: bool) {
        let Some(path) = file_dialog::ask_tab_file(self.hwnd, false) else {
            return;
        };
        let file = match std::fs::read(&path) {
            Ok(bytes) => TabFile::parse(&String::from_utf8_lossy(&bytes)),
            Err(error) => {
                self.warn(&format!("Cannot load the tabs:\n{error}"));
                return;
            }
        };
        let Some(file) = file else {
            self.warn("This file has no tabs saved by Ferrum Navigator.");
            return;
        };
        let panels = match file {
            TabFile::One(panel) => vec![(side, panel)],
            TabFile::Both(panels) => [Side::Left, Side::Right].into_iter().zip(*panels).collect(),
        };
        for (side, panel) in panels {
            let tabs = restored_tabs(&panel.tabs);
            self.edit_model(|nav| {
                if replace {
                    nav.open_tabs(side, tabs, panel.active_tab)
                } else {
                    nav.add_tabs(side, tabs)
                }
            });
        }
    }

    /// The mouse moved over a tab strip with the left button down.
    pub(super) fn drag_tab(&self, view: &PanelView) {
        let Some(from) = self.tab_dragged.get() else {
            return;
        };
        let to = view.tab_drop(from, pointer());
        if from != to {
            self.tab_dragged.set(Some(to));
            // Letting go is not a click on the tab.
            self.tab_chosen.set(true);
            self.edit_model(|nav| nav.move_tab(view.side, from, to));
        }
    }
}
