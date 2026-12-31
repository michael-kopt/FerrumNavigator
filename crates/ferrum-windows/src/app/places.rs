//! Where the panels can go: drives, devices, servers and containers, and the history.

use std::path::{Path, PathBuf};

use ferrum_core::panel::location;
use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown as _;
use ferrum_core::{Command, Side};
use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_DOWN};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetWindowRect, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, PostMessageW, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenuEx,
    WM_KEYDOWN,
};
use windows::core::HSTRING;

use super::{App, DEVICE_ITEMS, DriveSpace, HISTORY_BACK, HISTORY_FORWARD};
use crate::files::drives::{self, Space};
use crate::files::probe;
use crate::remote::connected;

impl App {
    /// Shows a panel's drive, and asks it anew how much is free.
    pub(super) fn show_space(&self, side: Side, location: Option<&Path>) {
        let root = location.and_then(drives::root_of).unwrap_or_default();
        let folder = location.unwrap_or(Path::new("")).to_path_buf();
        if device::abilities(&folder).far {
            let mut places = self.server_places.borrow_mut();
            places.insert(root.to_lowercase(), folder.clone());
        }
        let Ok(mut space) = self.space.try_borrow_mut() else {
            return;
        };
        let space = &mut space[side.index()];
        if space.root != root {
            *space = DriveSpace {
                root: root.clone(),
                ..DriveSpace::default()
            };
            self.view(side).set_drive(&root, "");
        }
        space.folder.clone_from(&folder);
        if space.asked {
            space.again = true;
        } else if !root.is_empty() {
            space.asked = drives::ask_space(self.hwnd, side, root, folder);
        }
    }

    pub(super) fn on_space(&self, told: Space) {
        let mut space = self.space.borrow_mut();
        let space = &mut space[told.side.index()];
        if space.root != told.root {
            // The panel has gone to another drive since.
            return;
        }
        space.asked = false;
        let current = space.folder == told.folder;
        if current && space.text != told.text {
            self.view(told.side).set_drive(&told.root, &told.text);
            space.text = told.text;
        }
        if std::mem::take(&mut space.again) || !current {
            space.asked = drives::ask_space(self.hwnd, told.side, told.root, space.folder.clone());
        }
    }

    /// Alt+F1 / Alt+F2: the drives and connected devices as a menu under the panel's drive button.
    /// Each entry's letter is its mnemonic; the panel's drive starts
    /// selected.
    pub(super) fn show_drive_menu(&self, side: Side) {
        let drives = drives::list();
        // Those on a cable, then those linked with Phone Link.
        let mut devices: Vec<(String, &str, PathBuf)> = probe::in_time(device::names)
            .unwrap_or_default()
            .into_iter()
            .map(|name| {
                let root = device::root(&name);
                (name, "Device", root)
            })
            .collect();
        let phones = probe::in_time(drives::linked_phones).unwrap_or_default();
        devices.extend(
            phones
                .into_iter()
                .map(|(name, storage)| (name, "Phone Link", storage)),
        );
        let first_server = devices.len();
        for root in connected::all() {
            let (name, kind) = connected::label(&root);
            devices.push((name, kind, root));
        }
        if drives.is_empty() {
            return;
        }
        let here = self
            .nav
            .try_borrow()
            .ok()
            .and_then(|nav| Some(nav.panel(side).location()?.to_path_buf()));
        let device_here = here.as_deref().and_then(|here| {
            devices
                .iter()
                .position(|(_, _, root)| here.starts_with(root) || device::same_place(here, root))
        });
        let current = here
            .as_deref()
            .filter(|_| device_here.is_none())
            .and_then(location::drive_letter);
        let mut bar = RECT::default();
        // SAFETY: builds, shows and destroys a popup menu owned by this
        // thread; the path bar is a live window. No model borrow is held
        // while the menu runs its modal loop.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            for drive in &drives {
                let flags = if Some(drive.letter) == current {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let text = HSTRING::from(drive.menu_text());
                let _ = AppendMenuW(menu, flags, drive.letter as usize, &text);
            }
            for (index, (name, kind, _)) in devices.iter().enumerate() {
                if index == first_server {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                let flags = if device_here == Some(index) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let text = HSTRING::from(format!("{}\t{kind}", name.replace('&', "&&")));
                let _ = AppendMenuW(menu, flags, DEVICE_ITEMS + index, &text);
            }
            let known = current
                .and_then(|c| drives.iter().position(|d| d.letter == c))
                .or(device_here.map(|index| drives.len() + index));
            if let Some(index) = known {
                for _ in 0..=index {
                    let _ = PostMessageW(
                        Some(self.hwnd),
                        WM_KEYDOWN,
                        WPARAM(VK_DOWN.0.into()),
                        LPARAM(0),
                    );
                }
            }
            let _ = GetWindowRect(self.view(side).drive, &mut bar);
            let chosen = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0,
                bar.left,
                bar.bottom,
                self.hwnd,
                None,
            )
            .0 as u32;
            let _ = DestroyMenu(menu);
            chosen
        };
        let device = (chosen as usize).checked_sub(DEVICE_ITEMS);
        if let Some((_, _, root)) = device.and_then(|index| devices.get(index)) {
            self.execute(Command::Activate(side));
            // On a server where it was last.
            let key = drives::root_of(root).unwrap_or_default().to_lowercase();
            let last = self.server_places.borrow().get(&key).cloned();
            let to = last.unwrap_or_else(|| root.clone());
            self.edit_model(|nav| nav.navigate(side, to, None));
            // SAFETY: moves focus to a live list of this thread.
            let _ = unsafe { SetFocus(Some(self.view(side).list)) };
            return;
        }
        let Some(letter) = char::from_u32(chosen).filter(char::is_ascii_uppercase) else {
            return;
        };
        let target = self
            .nav
            .try_borrow()
            .map(|nav| nav.drive_target(side, letter))
            .unwrap_or_else(|_| location::drive_root(letter));
        // A remembered folder may be gone; fall back to the root.
        let target = if probe::is_no_folder(&target) {
            location::drive_root(letter)
        } else {
            target
        };
        self.execute(Command::Activate(side));
        self.edit_model(|nav| nav.navigate(side, target, None));
        // SAFETY: moves focus to a live list of this thread.
        let _ = unsafe { SetFocus(Some(self.view(side).list)) };
    }

    /// Alt+Down: the panel's history as a menu under its path bar.
    pub(super) fn show_history_menu(&self, side: Side) {
        self.execute(Command::Activate(side));
        let (back, forward, current) = {
            let Ok(nav) = self.nav.try_borrow() else {
                return;
            };
            let history = nav.history(side);
            let paths = |places: &[ferrum_core::Place]| -> Vec<PathBuf> {
                places.iter().map(|p| p.path.clone()).collect()
            };
            (
                paths(&history.back),
                paths(&history.forward),
                nav.panel(side).location().map(Path::to_path_buf),
            )
        };
        if back.is_empty() && forward.is_empty() {
            return;
        }
        let label = |path: &Path| -> HSTRING {
            // Ampersands would turn into mnemonics.
            HSTRING::from(path.shown().replace('&', "&&"))
        };
        let mut bar = RECT::default();
        // SAFETY: builds, shows and destroys a popup menu owned by this
        // thread; the path bar is a live window. No model borrow is held
        // while the menu runs its modal loop.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            // Farthest forward place at the top, oldest back place at the bottom.
            for (i, path) in forward.iter().enumerate() {
                let steps = forward.len() - i;
                let _ = AppendMenuW(menu, MF_STRING, HISTORY_FORWARD + steps, &label(path));
            }
            if let Some(current) = &current {
                let _ = AppendMenuW(menu, MF_STRING | MF_CHECKED | MF_GRAYED, 0, &label(current));
            }
            for (i, path) in back.iter().enumerate().rev() {
                let steps = back.len() - i;
                let _ = AppendMenuW(menu, MF_STRING, HISTORY_BACK + steps, &label(path));
            }
            // Start on the previous place, so Enter goes back one: the menu
            // loop reads these keys before any typed by the user. (Keyboard
            // navigation also stops on the greyed current place.)
            let previous = forward.len() + usize::from(current.is_some());
            for _ in 0..=previous {
                let _ = PostMessageW(
                    Some(self.hwnd),
                    WM_KEYDOWN,
                    WPARAM(VK_DOWN.0.into()),
                    LPARAM(0),
                );
            }
            let _ = GetWindowRect(self.view(side).path, &mut bar);
            let chosen = TrackPopupMenuEx(
                menu,
                (TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN).0,
                bar.left,
                bar.bottom,
                self.hwnd,
                None,
            )
            .0 as usize;
            let _ = DestroyMenu(menu);
            chosen
        };
        let command = match chosen {
            0 => return,
            id if id > HISTORY_FORWARD => Command::HistoryForward(id - HISTORY_FORWARD),
            id if id > HISTORY_BACK => Command::HistoryBack(id - HISTORY_BACK),
            _ => return,
        };
        self.execute(command);
    }
}
