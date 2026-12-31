//! Remappable shortcuts: named actions, key chords and the map between
//! them.
//!
//! Keys are Windows virtual-key codes; names follow the Windows convention
//! (`Ctrl+Shift+Tab`, `Alt+F1`, `Num+`). Plain cursor keys are not part of
//! the map: list navigation stays fixed. Alt+F4 is never taken from the
//! system.

use std::fmt;

/// A command that a shortcut, a menu item or a function-key button runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Open,
    GoParent,
    SwitchPanel,
    ToggleMark,
    Refresh,
    SortByName,
    SortByExtension,
    SortByModified,
    SortBySize,
    HistoryBack,
    HistoryForward,
    HistoryList,
    QuickFilter,
    EditPath,
    DriveLeft,
    DriveRight,
    MarkByMask,
    UnmarkByMask,
    InvertMarks,
    InvertMarksAll,
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    Exit,
    /// The Explorer context menu for the targets.
    ContextMenu,
    FindFiles,
    DeletePermanently,
    Rename,
    /// Every file below the folder in one list, and back.
    BranchView,
    BranchOptions,
    MultiRename,
    /// Marks what differs between the two panels.
    Compare,
    CompareContents,
    /// The window that compares two folder trees.
    Synchronize,
    Unpack,
    Pack,
    View,
    Edit,
    Copy,
    Move,
    NewFolder,
    Delete,
    DuplicateTab,
    RenameTab,
    LockTab,
    /// Locked, but other folders may be shown in it.
    LockTabLoosely,
    CopyTab,
    SaveTabs,
    SaveTabsBoth,
    LoadTabs,
    ReplaceTabs,
    CloseAllTabs,
    CloseDuplicateTabs,
    TabList,
    BackgroundTransfers,
    MarkAll,
    /// Marks, and adds up what is in a folder.
    MarkAndSize,
    /// The window with the settings.
    Settings,
    UnmarkAll,
    MarkSameExtension,
    SaveMarks,
    RestoreMarks,
    SaveMarksToFile,
    LoadMarksFromFile,
    CopyNames,
    CopyPaths,
    CopyDetails,
    CopyPathDetails,
    CompareHideSame,
    ShowAll,
    ShowPrograms,
    ShowMarked,
    Unsorted,
    ReverseSort,
    /// The file under the cursor in place of the other panel.
    QuickView,
    MoveTabLeft,
    MoveTabRight,
    /// In the editor from the settings.
    EditExternally,
    Permissions,
    /// The window with the servers.
    NewConnection,
    Connections,
    SendCommand,
    Containers,
    /// The same folder as the user root, or as the usual one again.
    AsRoot,
    /// Leaves servers, chosen from a list.
    Disconnect,
    NewFile,
    /// The path as programs on the server know it.
    CopyServerPath,
    /// A terminal in the folder of the panel, on a server there.
    Terminal,
}

impl Action {
    pub const ALL: [Action; 89] = [
        Action::Open,
        Action::GoParent,
        Action::SwitchPanel,
        Action::ToggleMark,
        Action::Refresh,
        Action::SortByName,
        Action::SortByExtension,
        Action::SortByModified,
        Action::SortBySize,
        Action::HistoryBack,
        Action::HistoryForward,
        Action::HistoryList,
        Action::QuickFilter,
        Action::EditPath,
        Action::DriveLeft,
        Action::DriveRight,
        Action::MarkByMask,
        Action::UnmarkByMask,
        Action::InvertMarks,
        Action::InvertMarksAll,
        Action::NewTab,
        Action::CloseTab,
        Action::NextTab,
        Action::PreviousTab,
        Action::Exit,
        Action::View,
        Action::Edit,
        Action::Copy,
        Action::Move,
        Action::NewFolder,
        Action::Delete,
        // Appended so the ids of the actions above stay stable.
        Action::ContextMenu,
        Action::FindFiles,
        Action::DeletePermanently,
        Action::Rename,
        Action::BranchView,
        Action::BranchOptions,
        Action::MultiRename,
        Action::Unpack,
        Action::Pack,
        Action::Compare,
        Action::CompareContents,
        Action::Synchronize,
        Action::DuplicateTab,
        Action::RenameTab,
        Action::LockTab,
        Action::LockTabLoosely,
        Action::CopyTab,
        Action::SaveTabs,
        Action::SaveTabsBoth,
        Action::LoadTabs,
        Action::ReplaceTabs,
        Action::CloseAllTabs,
        Action::CloseDuplicateTabs,
        Action::TabList,
        Action::BackgroundTransfers,
        Action::MarkAll,
        Action::MarkAndSize,
        Action::Settings,
        Action::UnmarkAll,
        Action::MarkSameExtension,
        Action::SaveMarks,
        Action::RestoreMarks,
        Action::SaveMarksToFile,
        Action::LoadMarksFromFile,
        Action::CopyNames,
        Action::CopyPaths,
        Action::CopyDetails,
        Action::CopyPathDetails,
        Action::CompareHideSame,
        Action::ShowAll,
        Action::ShowPrograms,
        Action::ShowMarked,
        Action::Unsorted,
        Action::ReverseSort,
        Action::QuickView,
        Action::MoveTabLeft,
        Action::MoveTabRight,
        Action::EditExternally,
        Action::Permissions,
        Action::NewConnection,
        Action::Connections,
        Action::SendCommand,
        Action::Containers,
        Action::AsRoot,
        Action::Disconnect,
        Action::NewFile,
        Action::CopyServerPath,
        Action::Terminal,
    ];

    /// The name used in the settings file (`key.<id>=…`).
    pub fn id(self) -> &'static str {
        self.info().0
    }

    /// The name shown in menus and on function-key buttons.
    pub fn label(self) -> &'static str {
        self.info().1
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.id() == id)
    }

    fn info(self) -> (&'static str, &'static str) {
        match self {
            Action::Open => ("open", "Open"),
            Action::GoParent => ("parent", "Parent folder"),
            Action::SwitchPanel => ("switch_panel", "Other panel"),
            Action::ToggleMark => ("toggle_mark", "Mark"),
            Action::Refresh => ("refresh", "Refresh"),
            Action::SortByName => ("sort_name", "Sort by name"),
            Action::SortByExtension => ("sort_extension", "Sort by extension"),
            Action::SortByModified => ("sort_modified", "Sort by date"),
            Action::SortBySize => ("sort_size", "Sort by size"),
            Action::HistoryBack => ("back", "Back"),
            Action::HistoryForward => ("forward", "Forward"),
            Action::HistoryList => ("history", "History"),
            Action::QuickFilter => ("filter", "Quick filter"),
            Action::EditPath => ("edit_path", "Go to folder"),
            Action::DriveLeft => ("drive_left", "Left drive"),
            Action::DriveRight => ("drive_right", "Right drive"),
            Action::MarkByMask => ("mark_mask", "Mark by mask"),
            Action::UnmarkByMask => ("unmark_mask", "Unmark by mask"),
            Action::InvertMarks => ("invert_marks", "Invert marks"),
            Action::InvertMarksAll => ("invert_marks_all", "Invert marks with folders"),
            Action::NewTab => ("new_tab", "New tab"),
            Action::CloseTab => ("close_tab", "Close tab"),
            Action::NextTab => ("next_tab", "Next tab"),
            Action::PreviousTab => ("previous_tab", "Previous tab"),
            Action::Exit => ("exit", "Exit"),
            Action::ContextMenu => ("context_menu", "Context menu"),
            Action::FindFiles => ("find_files", "Find files"),
            Action::DeletePermanently => ("delete_permanently", "Delete permanently"),
            Action::Rename => ("rename", "Rename"),
            Action::BranchView => ("branch_view", "Branch view"),
            Action::BranchOptions => ("branch_options", "Branch view options"),
            Action::MultiRename => ("multi_rename", "Multi-rename"),
            Action::Compare => ("compare", "Compare panels"),
            Action::CompareContents => ("compare_contents", "Compare panels by contents"),
            Action::Synchronize => ("synchronize", "Synchronize folders"),
            Action::Pack => ("pack", "Pack files"),
            Action::Unpack => ("unpack", "Unpack archive"),
            Action::View => ("view", "View"),
            Action::Edit => ("edit", "Edit"),
            Action::EditExternally => ("edit_external", "Edit in external editor"),
            Action::Permissions => ("permissions", "Properties"),
            Action::Copy => ("copy", "Copy"),
            Action::Move => ("move", "Move"),
            Action::NewFolder => ("new_folder", "New folder"),
            Action::Delete => ("delete", "Delete"),
            Action::DuplicateTab => ("duplicate_tab", "Duplicate this tab"),
            Action::RenameTab => ("rename_tab", "Rename this tab"),
            Action::LockTab => ("lock_tab", "Lock this tab"),
            Action::LockTabLoosely => ("lock_tab_loosely", "Locked, but folder changes allowed"),
            Action::MoveTabLeft => ("move_tab_left", "Move tab to the left"),
            Action::MoveTabRight => ("move_tab_right", "Move tab to the right"),
            Action::CopyTab => ("copy_tab", "Copy tab to other panel"),
            Action::SaveTabs => ("save_tabs", "Save tabs to file"),
            Action::SaveTabsBoth => ("save_tabs_both", "Save tabs on both sides to file"),
            Action::LoadTabs => ("load_tabs", "Load tabs from file, keep current"),
            Action::ReplaceTabs => ("replace_tabs", "Load tabs from file, replace tabs"),
            Action::CloseAllTabs => ("close_all_tabs", "Close all tabs"),
            Action::CloseDuplicateTabs => ("close_duplicate_tabs", "Close duplicate tabs"),
            Action::TabList => ("tab_list", "Show list of all tabs"),
            Action::BackgroundTransfers => ("background_transfers", "Background transfers"),
            Action::MarkAll => ("mark_all", "Mark all"),
            Action::MarkAndSize => ("mark_size", "Mark, with the size of a folder"),
            Action::Settings => ("settings", "Settings"),
            Action::UnmarkAll => ("unmark_all", "Unmark all"),
            Action::MarkSameExtension => ("mark_extension", "Mark all with the same extension"),
            Action::SaveMarks => ("save_marks", "Save marks"),
            Action::RestoreMarks => ("restore_marks", "Restore marks"),
            Action::SaveMarksToFile => ("save_marks_file", "Save marks to a file"),
            Action::LoadMarksFromFile => ("load_marks_file", "Load marks from a file"),
            Action::CopyNames => ("copy_names", "Copy names to the clipboard"),
            Action::CopyPaths => ("copy_paths", "Copy names with path"),
            Action::CopyDetails => ("copy_details", "Copy names with details"),
            Action::CopyPathDetails => ("copy_path_details", "Copy names with path and details"),
            Action::CompareHideSame => ("compare_hide_same", "Compare, and hide the same files"),
            Action::ShowAll => ("show_all", "All files"),
            Action::ShowPrograms => ("show_programs", "Programs"),
            Action::ShowMarked => ("show_marked", "Only marked files"),
            Action::Unsorted => ("sort_none", "Unsorted"),
            Action::ReverseSort => ("sort_reverse", "Reversed order"),
            Action::QuickView => ("quick_view", "Quick view panel"),
            Action::NewConnection => ("new_connection", "New connection"),
            Action::Connections => ("connections", "Connections list"),
            Action::SendCommand => ("send_command", "Send command"),
            Action::Containers => ("containers", "Docker containers"),
            Action::AsRoot => ("as_root", "Work as root"),
            Action::Disconnect => ("disconnect", "Disconnect"),
            Action::NewFile => ("new_file", "New file"),
            Action::CopyServerPath => ("copy_server_path", "Copy server path"),
            Action::Terminal => ("terminal", "Open terminal here"),
        }
    }
}

/// A key with modifiers. `key` is a Windows virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Chord {
    pub const fn new(key: u16) -> Self {
        Self {
            key,
            ctrl: false,
            shift: false,
            alt: false,
        }
    }
    pub const fn ctrl(key: u16) -> Self {
        Self {
            ctrl: true,
            ..Self::new(key)
        }
    }
    pub const fn shift(key: u16) -> Self {
        Self {
            shift: true,
            ..Self::new(key)
        }
    }
    pub const fn alt(key: u16) -> Self {
        Self {
            alt: true,
            ..Self::new(key)
        }
    }
    pub const fn ctrl_shift(key: u16) -> Self {
        Self {
            ctrl: true,
            shift: true,
            ..Self::new(key)
        }
    }

    /// Parses `Ctrl+Shift+Tab`, `alt+f1`, `Num+`. Case and spaces around
    /// `+` do not matter.
    pub fn parse(text: &str) -> Option<Chord> {
        let mut rest = text.trim();
        let mut chord = Chord::new(0);
        loop {
            let lower = rest.to_ascii_lowercase();
            let Some((modifier, tail)) = lower.split_once('+') else {
                break;
            };
            let flag = match modifier.trim() {
                "ctrl" | "control" => &mut chord.ctrl,
                "shift" => &mut chord.shift,
                "alt" => &mut chord.alt,
                _ => break,
            };
            *flag = true;
            rest = rest[rest.len() - tail.len()..].trim_start();
        }
        chord.key = key_code(rest.trim())?;
        Some(chord)
    }

    /// Alt+F4 belongs to the system; plain cursor keys move the cursor.
    pub fn is_reserved(&self) -> bool {
        let alt_f4 = self.alt && !self.ctrl && self.key == 0x73;
        let plain = !(self.ctrl || self.shift || self.alt);
        let cursor = matches!(self.key, 0x21..=0x28); // PageUp…Down
        alt_f4 || (plain && cursor)
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.shift {
            f.write_str("Shift+")?;
        }
        if self.alt {
            f.write_str("Alt+")?;
        }
        match key_name(self.key) {
            Some(name) => f.write_str(&name),
            None => write!(f, "0x{:02X}", self.key),
        }
    }
}

const NAMED_KEYS: &[(u16, &str)] = &[
    (0x08, "Backspace"),
    (0x09, "Tab"),
    (0x0D, "Enter"),
    (0x1B, "Esc"),
    (0x20, "Space"),
    (0x21, "PageUp"),
    (0x22, "PageDown"),
    (0x23, "End"),
    (0x24, "Home"),
    (0x25, "Left"),
    (0x26, "Up"),
    (0x27, "Right"),
    (0x28, "Down"),
    (0x2D, "Insert"),
    (0x2E, "Delete"),
    (0x5D, "Menu"),
    (0x6A, "Num*"),
    (0x6B, "Num+"),
    (0x6D, "Num-"),
    (0x6E, "Num."),
    (0x6F, "Num/"),
];

fn key_name(key: u16) -> Option<String> {
    if let Some((_, name)) = NAMED_KEYS.iter().find(|(k, _)| *k == key) {
        return Some((*name).to_owned());
    }
    match key {
        0x30..=0x39 | 0x41..=0x5A => Some(char::from(key as u8).to_string()),
        0x60..=0x69 => Some(format!("Num{}", key - 0x60)),
        0x70..=0x87 => Some(format!("F{}", key - 0x6F)),
        _ => None,
    }
}

fn key_code(name: &str) -> Option<u16> {
    let lower = name.to_ascii_lowercase();
    let aliases: &[(&str, u16)] = &[
        ("return", 0x0D),
        ("escape", 0x1B),
        ("pgup", 0x21),
        ("pgdn", 0x22),
        ("ins", 0x2D),
        ("del", 0x2E),
        ("apps", 0x5D),
    ];
    if let Some((_, code)) = aliases.iter().find(|(alias, _)| *alias == lower) {
        return Some(*code);
    }
    if let Some((code, _)) = NAMED_KEYS
        .iter()
        .find(|(_, known)| known.eq_ignore_ascii_case(&lower))
    {
        return Some(*code);
    }
    let bytes = lower.as_bytes();
    if bytes.len() == 1 && (bytes[0].is_ascii_alphanumeric()) {
        return Some(u16::from(bytes[0].to_ascii_uppercase()));
    }
    if let Some(digits) = lower.strip_prefix('f')
        && let Ok(n @ 1..=24) = digits.parse::<u16>()
    {
        return Some(0x6F + n);
    }
    if let Some(digit) = lower.strip_prefix("num")
        && let Ok(n @ 0..=9) = digit.parse::<u16>()
    {
        return Some(0x60 + n);
    }
    None
}

/// Shortcuts for actions, with user overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    bindings: Vec<(Chord, Action)>,
}

impl Default for Keymap {
    fn default() -> Self {
        use Action as A;
        let bindings = vec![
            (Chord::new(0x0D), A::Open),
            (Chord::new(0x08), A::GoParent),
            (Chord::new(0x09), A::SwitchPanel),
            (Chord::new(0x2D), A::ToggleMark),
            (Chord::new(0x20), A::MarkAndSize),
            (Chord::ctrl(0x41), A::MarkAll),
            (Chord::ctrl(0x6B), A::MarkAll),
            (Chord::ctrl(0x6D), A::UnmarkAll),
            (Chord::alt(0x6B), A::MarkSameExtension),
            (Chord::new(0x6F), A::RestoreMarks),
            (Chord::ctrl(0x79), A::ShowAll),
            (Chord::ctrl(0x7A), A::ShowPrograms),
            (Chord::ctrl(0x76), A::Unsorted),
            (Chord::ctrl(0x52), A::Refresh),
            (Chord::ctrl(0x72), A::SortByName),
            (Chord::ctrl(0x73), A::SortByExtension),
            (Chord::ctrl(0x74), A::SortByModified),
            (Chord::ctrl(0x75), A::SortBySize),
            (Chord::alt(0x25), A::HistoryBack),
            (Chord::alt(0x27), A::HistoryForward),
            (Chord::alt(0x28), A::HistoryList),
            (Chord::ctrl(0x53), A::QuickFilter),
            (Chord::ctrl(0x7B), A::QuickFilter),
            (Chord::ctrl(0x4C), A::EditPath),
            (Chord::alt(0x70), A::DriveLeft),
            (Chord::alt(0x71), A::DriveRight),
            (Chord::new(0x6B), A::MarkByMask),
            (Chord::new(0x6D), A::UnmarkByMask),
            (Chord::new(0x6A), A::InvertMarks),
            (Chord::shift(0x6A), A::InvertMarksAll),
            (Chord::ctrl(0x54), A::NewTab),
            (Chord::ctrl(0x57), A::CloseTab),
            (Chord::ctrl_shift(0x54), A::DuplicateTab),
            (Chord::ctrl_shift(0x57), A::CloseAllTabs),
            (Chord::ctrl_shift(0x41), A::TabList),
            (Chord::ctrl_shift(0x21), A::MoveTabLeft),
            (Chord::ctrl_shift(0x22), A::MoveTabRight),
            (Chord::ctrl(0x09), A::NextTab),
            (Chord::ctrl_shift(0x09), A::PreviousTab),
            (Chord::new(0x72), A::View),
            (Chord::shift(0x79), A::ContextMenu),
            (Chord::new(0x5D), A::ContextMenu),
            (Chord::alt(0x76), A::FindFiles),
            (Chord::ctrl(0x51), A::QuickView),
            (Chord::ctrl(0x50), A::Terminal),
            (Chord::ctrl(0x42), A::BranchView),
            (Chord::ctrl_shift(0x42), A::BranchOptions),
            (Chord::ctrl(0x4D), A::MultiRename),
            (Chord::ctrl(0x46), A::Connections),
            (Chord::ctrl(0x44), A::Containers),
            (Chord::shift(0x71), A::Compare),
            (Chord::ctrl(0x71), A::CompareContents),
            (Chord::ctrl_shift(0x53), A::Synchronize),
            (Chord::alt(0x74), A::Pack),
            (Chord::alt(0x78), A::Unpack),
            (Chord::new(0x73), A::Edit),
            (Chord::alt(0x72), A::EditExternally),
            (Chord::alt(0x0D), A::Permissions),
            (Chord::new(0x74), A::Copy),
            (Chord::new(0x75), A::Move),
            (Chord::shift(0x75), A::Rename),
            (Chord::new(0x76), A::NewFolder),
            (Chord::shift(0x73), A::NewFile),
            (Chord::new(0x77), A::Delete),
            (Chord::new(0x2E), A::Delete),
            (Chord::shift(0x77), A::DeletePermanently),
            (Chord::shift(0x2E), A::DeletePermanently),
        ];
        Self { bindings }
    }
}

impl Keymap {
    /// The defaults with `key.<id>=<chords>` overrides applied in order.
    /// A value lists chords separated by commas; an empty value unbinds the
    /// action. A chord taken by an override leaves its previous action.
    /// Returns the map and a description of every override it ignored.
    pub fn with_overrides(overrides: &[(String, String)]) -> (Self, Vec<String>) {
        let mut map = Self::default();
        let mut problems = Vec::new();
        for (id, value) in overrides {
            let Some(action) = Action::from_id(id) else {
                problems.push(format!("key.{id}: unknown action"));
                continue;
            };
            let mut chords = Vec::new();
            for text in value.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                match Chord::parse(text) {
                    Some(chord) if chord.is_reserved() => {
                        problems.push(format!("key.{id}: {chord} is reserved"));
                    }
                    Some(chord) => chords.push(chord),
                    None => problems.push(format!("key.{id}: cannot read \"{text}\"")),
                }
            }
            map.bindings
                .retain(|(chord, bound)| *bound != action && !chords.contains(chord));
            map.bindings
                .extend(chords.into_iter().map(|chord| (chord, action)));
        }
        (map, problems)
    }

    pub fn action(&self, chord: Chord) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(bound, _)| *bound == chord)
            .map(|(_, action)| *action)
    }

    pub fn chords(&self, action: Action) -> impl Iterator<Item = Chord> + '_ {
        self.bindings
            .iter()
            .filter(move |(_, bound)| *bound == action)
            .map(|(chord, _)| *chord)
    }

    /// The first shortcut of an action, as shown next to menu items.
    pub fn shortcut(&self, action: Action) -> Option<String> {
        self.chords(action).next().map(|chord| chord.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_parse_and_print() {
        let cases = [
            ("Ctrl+Shift+Tab", "Ctrl+Shift+Tab"),
            ("alt + f1", "Alt+F1"),
            ("Num+", "Num+"),
            ("ctrl+num+", "Ctrl+Num+"),
            ("Shift+Num*", "Shift+Num*"),
            ("Ctrl+L", "Ctrl+L"),
            ("ctrl+7", "Ctrl+7"),
            ("Del", "Delete"),
            ("F24", "F24"),
            ("num5", "Num5"),
        ];
        for (text, shown) in cases {
            let chord = Chord::parse(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(chord.to_string(), shown);
            assert_eq!(Chord::parse(shown), Some(chord));
        }
        for bad in ["", "Ctrl+", "Hyper+X", "F25", "Ctrl+Shift"] {
            assert_eq!(Chord::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_action_has_a_unique_id_and_label() {
        let mut ids: Vec<_> = Action::ALL.iter().map(|a| a.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Action::ALL.len());
        for action in Action::ALL {
            assert_eq!(Action::from_id(action.id()), Some(action));
            assert!(!action.label().is_empty());
        }
    }

    #[test]
    fn defaults_follow_the_keyboard_contract() {
        let map = Keymap::default();
        let find = |text| map.action(Chord::parse(text).unwrap());
        assert_eq!(find("Alt+F1"), Some(Action::DriveLeft));
        assert_eq!(find("Ctrl+Shift+Tab"), Some(Action::PreviousTab));
        assert_eq!(find("Shift+Num*"), Some(Action::InvertMarksAll));
        assert_eq!(find("F5"), Some(Action::Copy));
        assert_eq!(find("Alt+F4"), None, "never taken from the system");
        assert_eq!(map.shortcut(Action::EditPath).as_deref(), Some("Ctrl+L"));
        assert_eq!(map.shortcut(Action::Exit), None);
        // No chord is bound twice.
        let mut chords: Vec<_> = map.bindings.iter().map(|(c, _)| *c).collect();
        let count = chords.len();
        chords.sort_by_key(|c| (c.key, c.ctrl, c.shift, c.alt));
        chords.dedup();
        assert_eq!(chords.len(), count);
    }

    #[test]
    fn overrides_rebind_unbind_and_take_chords_over() {
        let overrides = [
            ("edit_path".to_owned(), "Alt+D, Ctrl+L".to_owned()),
            ("exit".to_owned(), "F10".to_owned()),
            ("filter".to_owned(), String::new()),
            ("new_tab".to_owned(), "Ctrl+W".to_owned()), // takes Ctrl+W from close_tab
        ];
        let (map, problems) = Keymap::with_overrides(&overrides);
        assert!(problems.is_empty(), "{problems:?}");
        let find = |text| map.action(Chord::parse(text).unwrap());
        assert_eq!(find("Alt+D"), Some(Action::EditPath));
        assert_eq!(find("Ctrl+L"), Some(Action::EditPath));
        assert_eq!(map.shortcut(Action::EditPath).as_deref(), Some("Alt+D"));
        assert_eq!(find("F10"), Some(Action::Exit));
        assert_eq!(find("Ctrl+S"), None);
        assert_eq!(find("Ctrl+W"), Some(Action::NewTab));
        assert_eq!(find("Ctrl+T"), None, "the new binding replaced the old one");
        assert_eq!(map.chords(Action::CloseTab).count(), 0);
    }

    #[test]
    fn bad_overrides_are_reported_and_skipped() {
        let overrides = [
            ("teleport".to_owned(), "F2".to_owned()),
            ("exit".to_owned(), "Alt+F4".to_owned()),
            ("refresh".to_owned(), "Down, Ctrl+Banana, F5".to_owned()),
        ];
        let (map, problems) = Keymap::with_overrides(&overrides);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(map.chords(Action::Exit).count(), 0);
        assert_eq!(
            map.chords(Action::Refresh).collect::<Vec<_>>(),
            vec![Chord::new(0x74)],
            "the readable chord still applies"
        );
        assert_eq!(map.action(Chord::new(0x74)), Some(Action::Refresh));
    }

    #[test]
    fn the_guide_lists_every_shortcut() {
        let guide = include_str!("../../../docs/SHORTCUTS.txt");
        let table = guide.split("COMMANDS").nth(1).unwrap();
        let table = table.split("FIXED KEYS").next().unwrap();
        let keymap = Keymap::default();
        let mut listed = Vec::new();
        for line in table.lines().filter(|l| !l.trim().is_empty()).skip(1) {
            let (keys, rest) = line.split_once("  ").unwrap();
            let id = rest.split_whitespace().last().unwrap();
            let action = Action::from_id(id).unwrap_or_else(|| panic!("{line}"));
            let chords: Vec<String> = keymap.chords(action).map(|c| c.to_string()).collect();
            let expected = if action == Action::Exit {
                "Alt+F4".to_owned()
            } else {
                chords.join(", ")
            };
            assert_eq!(keys, expected, "{id}");
            listed.push(id);
        }
        for action in Action::ALL {
            let count = listed.iter().filter(|id| **id == action.id()).count();
            assert_eq!(count, 1, "{}", action.id());
        }
    }
}
