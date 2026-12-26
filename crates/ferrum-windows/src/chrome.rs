//! The menu bar and the function-key strip. Both are built from the keymap,
//! so they always show the shortcut that is in effect.

use ferrum_core::TabLock;
use ferrum_core::keymap::{Action, Keymap};
use ferrum_core::settings::ThemeChoice;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BS_PUSHBUTTON, CreateMenu, CreatePopupMenu, CreateWindowExW, HICON, HMENU,
    LoadIconW, MENU_ITEM_FLAGS, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MoveWindow, SW_HIDE,
    SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_SETFONT,
    WS_CHILD,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::dark;

/// Menu and button ids: actions are ACTION_BASE + their index in
/// `Action::ALL`; the rest are fixed.
const ACTION_BASE: u16 = 3000;
const THEME_SYSTEM: u16 = 4001;
const THEME_DARK: u16 = 4002;
const TOGGLE_FUNCTION_KEYS: u16 = 4003;
const EDIT_SETTINGS: u16 = 4004;
const RELOAD_SETTINGS: u16 = 4005;
const TOGGLE_UPDATES: u16 = 4006;
const CHECK_UPDATES: u16 = 4007;
const SHOW_UPDATE: u16 = 4008;
const THEME_LIGHT: u16 = 4009;
const PROGRAMS_FIRST: u16 = 4010;
const FULL_NAMES: u16 = 4011;
const FOLDER_BRACKETS: u16 = 4013;
const FIT_COLUMNS: u16 = 4012;

/// What a menu item or strip button asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    Action(Action),
    Theme(ThemeChoice),
    ToggleFunctionKeys,
    ToggleProgramsFirst,
    ToggleFullNames,
    ToggleFolderBrackets,
    ToggleFitColumns,
    EditSettings,
    ReloadSettings,
    /// Whether to look for a newer version at each start.
    ToggleUpdates,
    CheckUpdates,
    /// About the newer version that was found.
    ShowUpdate,
}

/// What the menus show besides the shortcuts.
#[derive(Debug, Clone, Copy)]
pub struct MenuState<'a> {
    pub theme: ThemeChoice,
    pub function_keys: bool,
    pub programs_first: bool,
    pub full_names: bool,
    pub fit_columns: bool,
    pub folder_brackets: bool,
    pub update_check: bool,
    /// A newer version, for an item of its own in the bar.
    pub newer: Option<&'a str>,
}

pub fn command_for(id: u16) -> Option<MenuCommand> {
    match id {
        THEME_SYSTEM => Some(MenuCommand::Theme(ThemeChoice::System)),
        THEME_LIGHT => Some(MenuCommand::Theme(ThemeChoice::Light)),
        THEME_DARK => Some(MenuCommand::Theme(ThemeChoice::Dark)),
        TOGGLE_FUNCTION_KEYS => Some(MenuCommand::ToggleFunctionKeys),
        PROGRAMS_FIRST => Some(MenuCommand::ToggleProgramsFirst),
        FULL_NAMES => Some(MenuCommand::ToggleFullNames),
        FOLDER_BRACKETS => Some(MenuCommand::ToggleFolderBrackets),
        FIT_COLUMNS => Some(MenuCommand::ToggleFitColumns),
        EDIT_SETTINGS => Some(MenuCommand::EditSettings),
        RELOAD_SETTINGS => Some(MenuCommand::ReloadSettings),
        TOGGLE_UPDATES => Some(MenuCommand::ToggleUpdates),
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
    Choice(u16, &'static str, bool),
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
        &[A::CopyTab],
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

/// The compact menu bar. Menu text shows the effective shortcut after a
/// tab, so remapped keys are visible where commands are found.
pub fn build_menu(keymap: &Keymap, state: MenuState) -> Result<HMENU> {
    let MenuState {
        theme,
        function_keys,
        programs_first,
        full_names,
        fit_columns,
        folder_brackets,
        update_check,
        newer,
    } = state;
    use Action as A;
    use Item::{Action as Do, Choice, Separator};
    let menus: [(&str, Vec<Item>); 6] = [
        (
            "&Files",
            vec![
                Do(A::Open),
                Do(A::GoParent),
                Do(A::EditPath),
                Do(A::Refresh),
                Do(A::ContextMenu),
                Do(A::FindFiles),
                Separator,
                Do(A::View),
                Do(A::Edit),
                Do(A::Copy),
                Do(A::Move),
                Do(A::BackgroundTransfers),
                Do(A::Rename),
                Do(A::MultiRename),
                Do(A::Pack),
                Do(A::Unpack),
                Do(A::NewFolder),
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
                Do(A::MarkAll),
                Do(A::MarkByMask),
                Do(A::UnmarkByMask),
                Do(A::InvertMarks),
                Do(A::InvertMarksAll),
                Separator,
                Do(A::Compare),
                Do(A::CompareContents),
                Do(A::Synchronize),
                Separator,
                Do(A::QuickFilter),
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
                Do(A::SortByName),
                Do(A::SortByExtension),
                Do(A::SortByModified),
                Do(A::SortBySize),
                Choice(PROGRAMS_FIRST, "E&xecutable files on top", programs_first),
                Separator,
                Choice(FULL_NAMES, "Extension &next to the name", full_names),
                Choice(FIT_COLUMNS, "&Autosize columns", fit_columns),
                Choice(
                    FOLDER_BRACKETS,
                    "Square &brackets around folders",
                    folder_brackets,
                ),
                Separator,
                Do(A::BranchView),
                Do(A::BranchOptions),
                Separator,
                Choice(THEME_LIGHT, "&Light theme", theme == ThemeChoice::Light),
                Choice(THEME_DARK, "&Dark theme", theme == ThemeChoice::Dark),
                Choice(
                    THEME_SYSTEM,
                    "Light or dark like &Windows",
                    theme == ThemeChoice::System,
                ),
                Separator,
                Choice(TOGGLE_FUNCTION_KEYS, "&Function-key bar", function_keys),
            ],
        ),
        (
            "&Options",
            vec![
                Choice(EDIT_SETTINGS, "&Edit settings file", false),
                Choice(RELOAD_SETTINGS, "&Reload settings", false),
                Separator,
                Choice(TOGGLE_UPDATES, "&Look for updates at start", update_check),
                Choice(CHECK_UPDATES, "Look for updates &now", false),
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
                    Item::Choice(id, text, checked) => {
                        let flags = if checked {
                            MF_CHECKED
                        } else {
                            MENU_ITEM_FLAGS(0)
                        };
                        AppendMenuW(
                            popup,
                            MF_STRING | flags,
                            usize::from(id),
                            &HSTRING::from(text),
                        )?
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
        assert_eq!(
            command_for(THEME_DARK),
            Some(MenuCommand::Theme(ThemeChoice::Dark))
        );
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
