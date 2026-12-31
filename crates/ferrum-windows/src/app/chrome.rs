//! The menu bar and the function-key strip. Both are built from the keymap,
//! so they always show the shortcut that is in effect.

use ferrum_core::keymap::{Action, Keymap};
use ferrum_core::{Filter, Panel, SortKey, TabLock};
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BS_PUSHBUTTON, CheckMenuItem, CheckMenuRadioItem, CreateMenu, CreatePopupMenu,
    CreateWindowExW, HICON, HMENU, LoadIconW, MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MoveWindow, SW_HIDE, SW_SHOW, SendMessageW, SetWindowTextW,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT, WS_CHILD,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::ui::dark;

/// Menu and button ids: actions are ACTION_BASE + their index in
/// `Action::ALL`; the rest are fixed.
const ACTION_BASE: u16 = 3000;
const EDIT_SETTINGS: u16 = 4004;
const RELOAD_SETTINGS: u16 = 4005;
const CHECK_UPDATES: u16 = 4007;
const SHOW_UPDATE: u16 = 4008;

/// What a menu item or strip button asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    Action(Action),
    EditSettings,
    ReloadSettings,
    CheckUpdates,
    /// About the newer version that was found.
    ShowUpdate,
}

pub fn command_for(id: u16) -> Option<MenuCommand> {
    match id {
        EDIT_SETTINGS => Some(MenuCommand::EditSettings),
        RELOAD_SETTINGS => Some(MenuCommand::ReloadSettings),
        CHECK_UPDATES => Some(MenuCommand::CheckUpdates),
        SHOW_UPDATE => Some(MenuCommand::ShowUpdate),
        _ => Action::ALL
            .get(usize::from(id.checked_sub(ACTION_BASE)?))
            .map(|&action| MenuCommand::Action(action)),
    }
}

fn action_id(action: Action) -> u16 {
    let index = Action::ALL.iter().position(|&a| a == action).unwrap_or(0);
    ACTION_BASE + index as u16
}

/// The shortcut shown for an action: the keymap's, or Alt+F4 for Exit,
/// which the system handles.
fn shortcut(keymap: &Keymap, action: Action) -> Option<String> {
    keymap
        .shortcut(action)
        .or_else(|| (action == Action::Exit).then(|| "Alt+F4".to_owned()))
}

enum Item {
    Action(Action),
    Separator,
    Other(u16, &'static str),
}

/// An entry of a popup menu that the caller shows.
#[derive(Debug)]
pub struct PopupItem {
    /// Its shortcut follows a tab character. Empty: a line.
    pub text: String,
    pub id: usize,
    pub checked: bool,
}

/// The menu of a tab, in the order of Total Commander's.
pub fn tab_menu(keymap: &Keymap, lock: &TabLock) -> Vec<PopupItem> {
    use Action as A;
    let groups: [&[Action]; 4] = [
        &[A::DuplicateTab, A::RenameTab, A::LockTab, A::LockTabLoosely],
        &[A::MoveTabLeft, A::MoveTabRight, A::CopyTab],
        &[A::SaveTabs, A::SaveTabsBoth, A::LoadTabs, A::ReplaceTabs],
        &[
            A::CloseTab,
            A::CloseAllTabs,
            A::CloseDuplicateTabs,
            A::TabList,
        ],
    ];
    let mut items = Vec::new();
    for group in groups {
        if !items.is_empty() {
            items.push(PopupItem {
                text: String::new(),
                id: 0,
                checked: false,
            });
        }
        items.extend(group.iter().map(|&action| {
            let label = match action {
                A::CloseTab => "Close this tab",
                _ => action.label(),
            };
            PopupItem {
                text: match shortcut(keymap, action) {
                    Some(keys) => format!("{label}\t{keys}"),
                    None => label.to_owned(),
                },
                id: usize::from(action_id(action)),
                checked: match action {
                    A::LockTab => *lock == TabLock::Folder,
                    A::LockTabLoosely => matches!(lock, TabLock::Home(_)),
                    _ => false,
                },
            }
        }));
    }
    items
}

/// The menu of files on a server or device, where Explorer's cannot be used;
/// without `items` that of the folder itself. `rights`: files there have
/// permissions.
pub fn file_menu(keymap: &Keymap, items: bool, on_server: bool, rights: bool) -> Vec<PopupItem> {
    use Action as A;
    let groups: [&[Action]; 3] = [
        if items {
            &[A::View, A::Edit, A::Rename, A::Delete]
        } else {
            &[]
        },
        &[A::NewFolder, A::NewFile],
        match (on_server, items && rights) {
            (true, true) => &[A::CopyServerPath, A::Permissions],
            (true, false) => &[A::CopyServerPath],
            _ => &[],
        },
    ];
    let mut menu = Vec::new();
    for group in groups.into_iter().filter(|group| !group.is_empty()) {
        if !menu.is_empty() {
            menu.push(PopupItem {
                text: String::new(),
                id: 0,
                checked: false,
            });
        }
        menu.extend(group.iter().map(|&action| PopupItem {
            text: match shortcut(keymap, action) {
                Some(keys) => format!("{}\t{keys}", action.label()),
                None => action.label().to_owned(),
            },
            id: usize::from(action_id(action)),
            checked: false,
        }));
    }
    menu
}

/// The compact menu bar. Menu text shows the effective shortcut after a
/// tab, so remapped keys are visible where commands are found.
/// `newer` is a newer version, for an item of its own in the bar.
pub fn build_menu(keymap: &Keymap, newer: Option<&str>) -> Result<HMENU> {
    use Action as A;
    use Item::{Action as Do, Other, Separator};
    let menus: [(&str, Vec<Item>); 7] = [
        (
            "&Files",
            vec![
                Do(A::Open),
                Do(A::GoParent),
                Do(A::EditPath),
                Do(A::ContextMenu),
                Do(A::FindFiles),
                Separator,
                Do(A::View),
                Do(A::Edit),
                Do(A::EditExternally),
                Do(A::Permissions),
                Do(A::Copy),
                Do(A::Move),
                Do(A::BackgroundTransfers),
                Do(A::Rename),
                Do(A::MultiRename),
                Do(A::Pack),
                Do(A::Unpack),
                Do(A::NewFolder),
                Do(A::NewFile),
                Do(A::Delete),
                Do(A::DeletePermanently),
                Separator,
                Do(A::Exit),
            ],
        ),
        (
            "&Mark",
            vec![
                Do(A::ToggleMark),
                Do(A::MarkAndSize),
                Separator,
                Do(A::MarkByMask),
                Do(A::UnmarkByMask),
                Do(A::MarkAll),
                Do(A::UnmarkAll),
                Do(A::InvertMarks),
                Do(A::InvertMarksAll),
                Do(A::MarkSameExtension),
                Separator,
                Do(A::SaveMarks),
                Do(A::RestoreMarks),
                Do(A::SaveMarksToFile),
                Do(A::LoadMarksFromFile),
                Separator,
                Do(A::CopyNames),
                Do(A::CopyPaths),
                Do(A::CopyDetails),
                Do(A::CopyPathDetails),
                Do(A::CopyServerPath),
                Separator,
                Do(A::Compare),
                Do(A::CompareContents),
                Do(A::CompareHideSame),
                Do(A::Synchronize),
            ],
        ),
        (
            "&Navigate",
            vec![
                Do(A::HistoryBack),
                Do(A::HistoryForward),
                Do(A::HistoryList),
                Separator,
                Do(A::DriveLeft),
                Do(A::DriveRight),
                Do(A::SwitchPanel),
                Separator,
                Do(A::Terminal),
            ],
        ),
        (
            "&Remote",
            vec![
                Do(A::NewConnection),
                Do(A::Connections),
                Do(A::Containers),
                Do(A::Disconnect),
                Do(A::SendCommand),
                Separator,
                Do(A::AsRoot),
            ],
        ),
        (
            "&Tabs",
            vec![
                Do(A::NewTab),
                Do(A::NextTab),
                Do(A::PreviousTab),
                Separator,
                Do(A::DuplicateTab),
                Do(A::RenameTab),
                Do(A::LockTab),
                Do(A::LockTabLoosely),
                Separator,
                Do(A::MoveTabLeft),
                Do(A::MoveTabRight),
                Do(A::CopyTab),
                Separator,
                Do(A::SaveTabs),
                Do(A::SaveTabsBoth),
                Do(A::LoadTabs),
                Do(A::ReplaceTabs),
                Separator,
                Do(A::CloseTab),
                Do(A::CloseAllTabs),
                Do(A::CloseDuplicateTabs),
                Do(A::TabList),
            ],
        ),
        (
            "&View",
            vec![
                Do(A::QuickView),
                Do(A::BranchView),
                Do(A::BranchOptions),
                Separator,
                Do(A::ShowAll),
                Do(A::ShowPrograms),
                Do(A::ShowMarked),
                Do(A::QuickFilter),
                Separator,
                Do(A::SortByName),
                Do(A::SortByExtension),
                Do(A::SortByModified),
                Do(A::SortBySize),
                Do(A::Unsorted),
                Separator,
                Do(A::ReverseSort),
                Separator,
                Do(A::Refresh),
            ],
        ),
        (
            "&Options",
            vec![
                Do(A::Settings),
                Separator,
                Other(EDIT_SETTINGS, "&Edit fn.ini"),
                Other(RELOAD_SETTINGS, "&Reload fn.ini"),
                Separator,
                Other(CHECK_UPDATES, "&Look for updates now"),
            ],
        ),
    ];
    // SAFETY: creates menus owned by this thread; on success the bar is
    // handed to the window (SetMenu), which destroys it with itself.
    unsafe {
        let bar = CreateMenu()?;
        for (title, items) in menus {
            let popup = CreatePopupMenu()?;
            for item in items {
                match item {
                    Item::Action(action) => {
                        let text = match shortcut(keymap, action) {
                            Some(keys) => format!("{}\t{keys}", action.label()),
                            None => action.label().to_owned(),
                        };
                        AppendMenuW(
                            popup,
                            MF_STRING,
                            usize::from(action_id(action)),
                            &HSTRING::from(text),
                        )?;
                    }
                    Item::Separator => AppendMenuW(popup, MF_SEPARATOR, 0, None)?,
                    Item::Other(id, text) => {
                        AppendMenuW(popup, MF_STRING, usize::from(id), &HSTRING::from(text))?
                    }
                }
            }
            AppendMenuW(bar, MF_POPUP, popup.0 as usize, &HSTRING::from(title))?;
        }
        if let Some(version) = newer {
            let text = HSTRING::from(format!("Version {version} is a&vailable"));
            AppendMenuW(bar, MF_STRING, usize::from(SHOW_UPDATE), &text)?;
        }
        Ok(bar)
    }
}

/// Shows in the menus what the active panel shows, and how.
pub fn show_state(bar: HMENU, panel: &Panel, quick_view: bool) {
    use Action as A;
    let filter = panel.filter();
    let sort = panel.sort();
    let key = |key| sort.key == key;
    // Of these one at a time, which gets a dot.
    let choices = [
        (A::ShowAll, filter.is_none()),
        (A::ShowPrograms, filter.is_some_and(Filter::is_programs)),
        (A::ShowMarked, filter.is_some_and(Filter::is_only)),
        (A::QuickFilter, filter.is_some_and(Filter::is_typed)),
        (A::SortByName, key(SortKey::Name)),
        (A::SortByExtension, key(SortKey::Extension)),
        (A::SortByModified, key(SortKey::Modified)),
        (A::SortBySize, key(SortKey::Size)),
        (A::Unsorted, key(SortKey::Unsorted)),
    ];
    let switches = [
        (A::QuickView, quick_view),
        (A::BranchView, panel.branch().is_some()),
        (A::ReverseSort, sort.descending),
        (
            A::AsRoot,
            panel
                .location()
                .is_some_and(ferrum_core::remote::device::is_as_root),
        ),
    ];
    let set = |action, on| {
        let state = if on { MF_CHECKED } else { MF_UNCHECKED };
        // SAFETY: a plain call for a menu of this thread; an id that is not
        // there does nothing.
        unsafe { CheckMenuItem(bar, action_id(action).into(), state.0) };
    };
    for (action, on) in choices {
        set(action, false);
        if on {
            let id = action_id(action).into();
            // SAFETY: as above.
            let _ = unsafe { CheckMenuRadioItem(bar, id, id, id, MF_BYCOMMAND.0) };
        }
    }
    for (action, on) in switches {
        set(action, on);
    }
}

/// The id that opens the list of background transfers.
pub fn background_id() -> u16 {
    action_id(Action::BackgroundTransfers)
}

/// The buttons along the bottom edge, in the classic order.
const STRIP: [Action; 7] = [
    Action::View,
    Action::Edit,
    Action::Copy,
    Action::Move,
    Action::NewFolder,
    Action::Delete,
    Action::Exit,
];

#[derive(Debug)]
pub struct FunctionStrip {
    buttons: Vec<(HWND, Action)>,
}

/// The program's icon, for the title bars and the taskbar. Windows takes the
/// small one from the same resource. Shared: never destroyed.
pub fn app_icon() -> HICON {
    // SAFETY: resource 1 is embedded by `build.rs`; a missing one is an error
    // and gives the default icon.
    unsafe {
        GetModuleHandleW(None)
            .and_then(|module| LoadIconW(Some(module.into()), PCWSTR(1 as _)))
            .unwrap_or_default()
    }
}

impl FunctionStrip {
    pub fn create(parent: HWND, instance: HINSTANCE) -> Result<Self> {
        let mut buttons = Vec::with_capacity(STRIP.len());
        for action in STRIP {
            // SAFETY: `parent` is a live window; the id goes in the menu slot
            // as required for children.
            let button = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    None,
                    WS_CHILD | WINDOW_STYLE(BS_PUSHBUTTON as u32),
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    Some(HMENU(usize::from(action_id(action)) as *mut _)),
                    Some(instance),
                    None,
                )?
            };
            buttons.push((button, action));
        }
        Ok(Self { buttons })
    }

    /// "F5 Copy": the shortcut first, as on a keyboard.
    pub fn set_labels(&self, keymap: &Keymap) {
        for &(button, action) in &self.buttons {
            let text = match shortcut(keymap, action) {
                Some(keys) => format!("{keys} {}", action.label()),
                None => action.label().to_owned(),
            };
            // SAFETY: `button` is a live control.
            let _ = unsafe { SetWindowTextW(button, &HSTRING::from(text)) };
        }
    }

    pub fn set_font(&self, font: HFONT) {
        for &(button, _) in &self.buttons {
            // SAFETY: plain message to a live control.
            unsafe {
                SendMessageW(
                    button,
                    WM_SETFONT,
                    Some(windows::Win32::Foundation::WPARAM(font.0 as usize)),
                    Some(windows::Win32::Foundation::LPARAM(1)),
                )
            };
        }
    }

    pub fn set_dark(&self, dark: bool) {
        for &(button, _) in &self.buttons {
            dark::control(button, dark);
        }
    }

    pub fn show(&self, show: bool) {
        for &(button, _) in &self.buttons {
            // SAFETY: shows or hides a live control.
            let _ = unsafe { ShowWindow(button, if show { SW_SHOW } else { SW_HIDE }) };
        }
    }

    /// Spreads the buttons evenly over the row.
    pub fn layout(&self, top: i32, width: i32, height: i32) {
        let count = self.buttons.len() as i32;
        for (i, &(button, _)) in (0..).zip(&self.buttons) {
            let left = width * i / count;
            let right = width * (i + 1) / count;
            // SAFETY: moves a live control.
            let _ = unsafe { MoveWindow(button, left, top, right - left, height, true) };
        }
    }

    pub fn contains(&self, hwnd: HWND) -> bool {
        self.buttons.iter().any(|&(button, _)| button == hwnd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_map_back_to_commands() {
        for action in Action::ALL {
            assert_eq!(
                command_for(action_id(action)),
                Some(MenuCommand::Action(action))
            );
        }
        assert_eq!(command_for(EDIT_SETTINGS), Some(MenuCommand::EditSettings));
        assert_eq!(command_for(ACTION_BASE + 500), None);
        assert_eq!(command_for(1), None);
    }

    #[test]
    fn exit_shows_the_system_shortcut_unless_remapped() {
        let keymap = Keymap::default();
        assert_eq!(shortcut(&keymap, Action::Exit).as_deref(), Some("Alt+F4"));
        let (remapped, _) = Keymap::with_overrides(&[("exit".into(), "F10".into())]);
        assert_eq!(shortcut(&remapped, Action::Exit).as_deref(), Some("F10"));
    }
}
