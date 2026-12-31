//! The settings files: `fn.ini` with what the user chooses, and
//! `fn-remote.ini` with the servers, and
//! `fn-state.ini` with what the program remembers by itself (open tabs, column
//! widths, window placement, typed texts).
//!
//! Plain `key=value` text files, readable and editable by hand. `[Sections]`
//! only help the reader: a key means the same in each of them. Unknown keys
//! and malformed values are ignored, so a newer or hand-edited file still
//! loads. Up to version 1.1 there was one file; it is read as well, and
//! written as two. Saving writes a temporary file and renames it into place,
//! keeping the previous file as a backup; a file that is unreadable or lacks
//! the closing `end` line (a torn write) is moved aside and the backup is used
//! instead.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::archive::Format;
use crate::jobs::plan::Overwrite;
use crate::jobs::rename::{Preset, Typed};
use crate::panel::loader::Side;
use crate::panel::navigator::{TabLock, TabTag};
use crate::panel::sort::{Sort, SortKey};
use crate::remote::servers::{Protocol, Server};
use crate::tuning::{self, Tuning, parse_color, words};

const VERSION: u32 = 1;
/// The settings file, and its name up to 1.1.
pub const FILE_NAME: &str = "fn.ini";
const OLD_NAME: &str = "settings.ini";
/// Beside it: what synchronized folders had in common (see `sync_memory`).
const SYNC: &str = "sync";
const END: &str = "end";
/// Says that the lines with colors are all there are.
const ALL_COLORS: &str = "colors=all";

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub active: Side,
    /// The left panel's share of the width, 0.1 to 0.9.
    pub split: f32,
    pub window: Option<WindowPlacement>,
    pub panels: [PanelSettings; 2],
    pub theme: ThemeChoice,
    /// The font of the file lists, as `Name size`; see [`parse_font`].
    pub font: String,
    pub function_keys: bool,
    /// Files that can be run come right after the folders.
    pub programs_first: bool,
    /// Extensions stay with the names; their column is only for sorting.
    pub full_names: bool,
    /// Columns are as wide as what is in them.
    pub fit_columns: bool,
    /// Folders are shown as `[name]`.
    pub folder_brackets: bool,
    /// The mouse does not move the separator between the panels.
    pub lock_split: bool,
    /// `key.<action>=<chords>` overrides, in file order (see `keymap`).
    pub keys: Vec<(String, String)>,
    /// What the panels show before the names.
    pub icons: Icons,
    /// Of the names. The last one that has an extension counts.
    pub extension_colors: Vec<ExtensionColor>,
    /// Command line for Alt+F3; empty means Notepad. See [`editor_command`].
    pub editor: String,
    /// The folder of UnRAR, which is free and unpacks RAR archives.
    pub unrar: String,
    /// The folder of Rar, which packs and changes them.
    pub rar: String,
    /// Unpacking more than this many GB, or files, asks first.
    pub unpack_ask_gb: u64,
    pub unpack_ask_files: u64,
    /// Dates this many seconds apart count as the same when comparing.
    pub compare_seconds: u64,
    /// Ask at the start, once a day, whether there is a newer version.
    pub update_check: bool,
    /// When that was last done, in seconds since 1970, and the version found.
    pub update_checked: u64,
    pub update_found: String,
    /// What the branch view lists (see [`crate::BranchOptions`]).
    pub branch: String,
    /// Saved rules of the multi-rename window.
    pub rename_presets: Vec<Preset>,
    pub rename_typed: Typed,
    /// Typed before in the window for synchronizing, the latest first.
    pub sync_masks: Vec<String>,
    /// The same for new folders.
    pub new_folders: Vec<String>,
    pub copy: CopySettings,
    /// Reached over SSH.
    pub servers: Vec<Server>,
    /// Addresses with ports, and the fingerprints of the certificates that the
    /// user trusts there.
    pub certificates: Vec<(String, String)>,
    /// What only the file has.
    pub tuning: Tuning,
}

/// What the copy and move window starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySettings {
    pub overwrite: Overwrite,
    /// The boxes that are checked, of [`CopySettings::BOXES`].
    pub checked: Vec<&'static str>,
    /// The advanced options are shown.
    pub advanced: bool,
    /// Typed before, the latest first.
    pub targets: Vec<String>,
    pub types: Vec<String>,
    /// For new archives: the format, and how hard to compress, 0 to 9.
    pub packer: Format,
    pub pack_level: u8,
}

impl Default for CopySettings {
    fn default() -> Self {
        Self {
            overwrite: Overwrite::Ask,
            checked: Vec::new(),
            advanced: false,
            targets: Vec::new(),
            types: Vec::new(),
            packer: Format::Zip,
            pack_level: crate::archive::pack::LEVEL,
        }
    }
}

impl CopySettings {
    pub const BOXES: [&'static str; 7] = [
        "verify",
        "permissions",
        "skip_unreadable",
        "replace_read_only",
        "skip_links",
        "sparse",
        "hard_links",
    ];

    /// Puts `text` first in a list of typed texts.
    pub fn remember(list: &mut Vec<String>, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        list.retain(|t| t.to_lowercase() != text.to_lowercase());
        list.insert(0, text.to_owned());
        list.truncate(tuning::numbers().typed_length as usize);
    }

    fn read(&mut self, value: &str) {
        for word in value.split_whitespace() {
            if let Some((rule, ..)) = Overwrite::ALL.iter().find(|(_, key, _)| *key == word) {
                self.overwrite = *rule;
            }
            self.checked
                .extend(Self::BOXES.iter().find(|name| **name == word));
        }
    }

    fn write(&self, text: &mut String) {
        let rule = Overwrite::ALL.iter().find(|(o, ..)| *o == self.overwrite);
        let mut words = vec![rule.map_or("ask", |(_, key, _)| key)];
        words.extend(&self.checked);
        text.push_str("# What the window for copying starts with\n");
        text.push_str(&format!("copy_options={}\n", words.join(" ")));
    }

    fn write_state(&self, text: &mut String) {
        text.push_str(&format!("copy_show_advanced={}\n", u8::from(self.advanced)));
        text.push_str(&format!("packer={}\n", &self.packer.ending()[1..]));
        text.push_str(&format!("pack_level={}\n", self.pack_level));
        for (key, list) in [("copy_target", &self.targets), ("copy_type", &self.types)] {
            for typed in list.iter().filter(|t| !t.contains(['\r', '\n'])) {
                text.push_str(&format!("{key}={typed}\n"));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Light or dark, as Windows is set.
    #[default]
    System,
    /// Black on light grey.
    Light,
    /// White and grey on near black.
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Icons {
    None,
    /// One for each kind of file.
    #[default]
    Generic,
    /// Those of Windows for programs and shortcuts, generic ones otherwise.
    Programs,
    /// Those of Windows.
    Original,
}

impl Icons {
    const NAMES: [(Icons, &'static str); 4] = [
        (Icons::None, "none"),
        (Icons::Generic, "generic"),
        (Icons::Programs, "programs"),
        (Icons::Original, "original"),
    ];
}

/// `color=#rrggbb #rrggbb ext ext …`: names with these extensions use the
/// first color in the Light theme and the second in Dark. One color is for
/// both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionColor {
    /// 0xRRGGBB.
    pub light: u32,
    pub dark: u32,
    /// Lower case, without the dot. [`ExtensionColor::OTHERS`] stands for all
    /// that no line has.
    pub extensions: Vec<String>,
}

impl ExtensionColor {
    pub const OTHERS: &'static str = "*";

    /// A few colors that can be learned, where icons tell the exact type.
    pub fn standard() -> Vec<Self> {
        use crate::panel::icon_kind::IconKind as K;
        let groups: [(u32, u32, &[K], &str); 13] = [
            (0x0000E0, 0x00FFFF, &[K::Executable, K::Script], "lnk pif"),
            (
                0x386100,
                0x93C763,
                &[K::Archive, K::DiskImage, K::Package],
                "",
            ),
            (0xA33A3A, 0xFF6464, &[K::Temporary], ""),
            (0x006400, 0x33BB33, &[K::Text], ""),
            (0x5A5A00, 0xB4B400, &[K::Config], ""),
            (0x8B3A2F, 0xD98880, &[K::Document], ""),
            (0x005FA0, 0x3FA7F0, &[K::Spreadsheet], ""),
            (0x860086, 0xD27AD2, &[K::Pdf, K::Ebook, K::Presentation], ""),
            (0x7D4A78, 0xC39BC0, &[K::Database], ""),
            (0x00656A, 0x5FB3B3, &[K::Code], ""),
            (0x8E4000, 0xFF8A1F, &[K::Audio], ""),
            (0x6A1FC0, 0xB57CFF, &[K::Video], ""),
            (0x3A5F85, 0x8FB3D9, &[K::Image, K::Font], ""),
        ];
        let mut all: Vec<Self> = groups
            .into_iter()
            .map(|(light, dark, kinds, more)| {
                let of = kinds
                    .iter()
                    .flat_map(|kind| K::EXTENSIONS.iter().filter(move |(k, ..)| k == kind));
                let mut extensions: Vec<String> = of.flat_map(|(.., list)| words(list)).collect();
                extensions.extend(words(more));
                Self {
                    light,
                    dark,
                    extensions,
                }
            })
            .collect();
        all.push(Self {
            light: 0x000000,
            dark: 0xC8C8C8,
            extensions: vec![Self::OTHERS.to_owned()],
        });
        all
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            active: Side::Left,
            split: 0.5,
            window: None,
            panels: Default::default(),
            theme: ThemeChoice::System,
            font: String::new(),
            function_keys: true,
            programs_first: false,
            full_names: false,
            fit_columns: false,
            folder_brackets: true,
            lock_split: false,
            editor: String::new(),
            unrar: String::new(),
            rar: String::new(),
            unpack_ask_gb: 10,
            unpack_ask_files: 100_000,
            compare_seconds: 2,
            update_check: false,
            update_checked: 0,
            update_found: String::new(),
            branch: String::new(),
            rename_presets: Vec::new(),
            rename_typed: Typed::default(),
            sync_masks: Vec::new(),
            new_folders: Vec::new(),
            servers: Vec::new(),
            certificates: Vec::new(),
            copy: CopySettings::default(),
            tuning: Tuning::default(),
            keys: Vec::new(),
            icons: Icons::default(),
            extension_colors: ExtensionColor::standard(),
        }
    }
}

/// The normal (restored) window rectangle, in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PanelSettings {
    pub tabs: Vec<SavedTab>,
    pub active_tab: usize,
    /// Widths of the fixed columns at 96 DPI, in display order after the
    /// name column. Empty: the defaults.
    pub columns: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedTab {
    pub location: PathBuf,
    pub sort: Sort,
    pub tag: TabTag,
}

impl PanelSettings {
    /// Reads one line about the panel's tabs. False when it is not one.
    fn read_tab_line(&mut self, key: &str, value: &str) -> bool {
        match (key, self.tabs.last_mut()) {
            ("tab", _) => self.tabs.extend(parse_tab(value)),
            ("tab_name", Some(tab)) => {
                tab.tag.name = (!value.is_empty()).then(|| value.to_owned());
            }
            ("tab_lock", Some(tab)) => {
                tab.tag.lock = match value.split_once(' ') {
                    None if value == "folder" => TabLock::Folder,
                    Some(("home", home)) => TabLock::Home(PathBuf::from(home.trim())),
                    _ => TabLock::Open,
                }
            }
            ("active_tab", _) => self.active_tab = value.parse().unwrap_or(0),
            _ => return false,
        }
        true
    }

    fn write_tabs(&self, text: &mut String, name: &str) {
        for tab in &self.tabs {
            text.push_str(&format!(
                "{name}.tab={} {} {}\n",
                sort_key_name(tab.sort.key),
                if tab.sort.descending { "desc" } else { "asc" },
                tab.location.display()
            ));
            if let Some(given) = &tab.tag.name {
                text.push_str(&format!("{name}.tab_name={given}\n"));
            }
            match &tab.tag.lock {
                TabLock::Open => {}
                TabLock::Folder => text.push_str(&format!("{name}.tab_lock=folder\n")),
                TabLock::Home(home) => {
                    text.push_str(&format!("{name}.tab_lock=home {}\n", home.display()));
                }
            }
        }
        text.push_str(&format!("{name}.active_tab={}\n", self.active_tab));
    }
}

/// What a file of saved tabs holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabFile {
    /// One panel's tabs, for whichever panel loads them.
    One(PanelSettings),
    Both(Box<[PanelSettings; 2]>),
}

const TAB_FILE: &str = "ferrum_tabs=1";

impl TabFile {
    pub fn to_text(&self) -> String {
        let mut text = format!("{TAB_FILE}\n");
        match self {
            TabFile::One(panel) => panel.write_tabs(&mut text, "panel"),
            TabFile::Both(panels) => {
                for side in [Side::Left, Side::Right] {
                    panels[side.index()].write_tabs(&mut text, side_name(side));
                }
            }
        }
        text.push_str(END);
        text.push('\n');
        text
    }

    /// `None` when the text is not a complete file of tabs, or has none.
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text
            .trim_start_matches('\u{feff}')
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        if lines.next()? != TAB_FILE {
            return None;
        }
        let mut one = PanelSettings::default();
        let mut both = [PanelSettings::default(), PanelSettings::default()];
        loop {
            let line = lines.next()?;
            if line == END {
                break;
            }
            let Some((name, value)) = line.split_once('=') else {
                continue;
            };
            let Some((panel, key)) = name.trim().split_once('.') else {
                continue;
            };
            let panel = match parse_side(panel) {
                Some(side) => &mut both[side.index()],
                None => &mut one,
            };
            panel.read_tab_line(key, value.trim());
        }
        if !one.tabs.is_empty() {
            Some(TabFile::One(one))
        } else if both.iter().any(|panel| !panel.tabs.is_empty()) {
            Some(TabFile::Both(Box::new(both)))
        } else {
            None
        }
    }
}

impl Settings {
    /// Reads the text of the settings file and, if there is one, of the state
    /// file. `None` when one of them is not complete (no version line or no
    /// `end` line).
    pub fn parse(text: &str, state: Option<&str>) -> Option<Self> {
        let own = pairs(text)?;
        let state = match state {
            Some(state) => Some(pairs(state)?),
            None => None,
        };
        let mut settings = Settings::default();
        // These lists are replaced as a whole. Without the first line the
        // colors are from version 1.1, where they added to the standard ones.
        if text.lines().any(|line| line.trim() == ALL_COLORS) {
            settings.extension_colors.clear();
        }
        if own.iter().any(|(key, _)| *key == "copy_filter") {
            settings.tuning.filters.clear();
        }
        // Without a state file this one is from before there were two.
        let split = state.is_some();
        for (key, value) in own {
            if !(split && is_state(key)) {
                settings.apply(key, value);
            }
        }
        for (key, value) in state.into_iter().flatten() {
            if is_state(key) {
                settings.apply(key, value);
            }
        }
        Some(settings)
    }

    fn apply(&mut self, key: &str, value: &str) {
        if self.tuning.read(key, value) {
            return;
        }
        match key {
            "icons" => {
                let named = Icons::NAMES.iter().find(|(_, name)| *name == value);
                self.icons = named.map_or(self.icons, |(icons, _)| *icons);
            }
            "active" => {
                if let Some(side) = parse_side(value) {
                    self.active = side;
                }
            }
            "split" => {
                if let Ok(split) = value.parse::<f32>()
                    && (0.1..=0.9).contains(&split)
                {
                    self.split = split;
                }
            }
            "window" => self.window = parse_window(value).or(self.window),
            "theme" => match value {
                "system" => self.theme = ThemeChoice::System,
                "light" => self.theme = ThemeChoice::Light,
                // Its name in 1.0.
                "dark" | "navigator" => self.theme = ThemeChoice::Dark,
                _ => {}
            },
            "function_keys" => match value {
                "0" => self.function_keys = false,
                "1" => self.function_keys = true,
                _ => {}
            },
            "programs_first" => self.programs_first = value == "1",
            "full_names" => self.full_names = value == "1",
            "fit_columns" => self.fit_columns = value == "1",
            "folder_brackets" => self.folder_brackets = value != "0",
            "lock_split" => self.lock_split = value == "1",
            "font" => value.clone_into(&mut self.font),
            "editor" => value.clone_into(&mut self.editor),
            "unrar" => value.clone_into(&mut self.unrar),
            "rar" => value.clone_into(&mut self.rar),
            // Up to version 1.2 one folder was for both.
            "winrar" => {
                for folder in [&mut self.unrar, &mut self.rar] {
                    if folder.is_empty() {
                        value.clone_into(folder);
                    }
                }
            }
            "unpack_ask_gb" => {
                self.unpack_ask_gb = value.parse().unwrap_or(self.unpack_ask_gb);
            }
            "unpack_ask_files" => {
                self.unpack_ask_files = value.parse().unwrap_or(self.unpack_ask_files);
            }
            "compare_seconds" => {
                self.compare_seconds = value.parse().unwrap_or(self.compare_seconds);
            }
            // Only a clear yes: it goes to the network.
            "update_check" => self.update_check = value == "1",
            "update_checked" => self.update_checked = value.parse().unwrap_or(0),
            "update_found" => value.clone_into(&mut self.update_found),
            "branch" => value.clone_into(&mut self.branch),
            "rename_preset" => self.rename_presets.extend(Preset::parse(value)),
            "sync_mask" => self.sync_masks.push(value.to_owned()),
            "new_folder" => self.new_folders.push(value.to_owned()),
            // From before the servers had a file of their own.
            "server" => self.servers.extend(Server::parse(Protocol::Sftp, value)),
            "copy_options" => self.copy.read(value),
            "copy_show_advanced" => self.copy.advanced = value != "0",
            "packer" => {
                let known = Format::ALL.into_iter().find(|f| &f.ending()[1..] == value);
                self.copy.packer = known.unwrap_or(self.copy.packer);
            }
            "pack_level" => {
                let level = value.parse().ok().filter(|level| *level <= 9);
                self.copy.pack_level = level.unwrap_or(self.copy.pack_level);
            }
            "copy_target" => self.copy.targets.push(value.to_owned()),
            "copy_type" => self.copy.types.push(value.to_owned()),
            "color" => self.extension_colors.extend(parse_extension_color(value)),
            _ if key.starts_with("rename_typed.") => {
                self.rename_typed.read(&key["rename_typed.".len()..], value);
            }
            _ if key.starts_with("key.") => {
                self.keys
                    .push((key["key.".len()..].to_owned(), value.to_owned()));
            }
            _ => {
                let Some((side, key)) = key.split_once('.') else {
                    return;
                };
                let Some(side) = parse_side(side) else {
                    return;
                };
                let panel = &mut self.panels[side.index()];
                match key {
                    _ if panel.read_tab_line(key, value) => {}
                    "columns" => {
                        let widths: Option<Vec<i32>> = value
                            .split_whitespace()
                            .map(|w| w.parse().ok().filter(|w| (8..=2000).contains(w)))
                            .collect();
                        panel.columns = widths.unwrap_or_default();
                    }
                    _ => {}
                }
            }
        }
    }

    /// What the user chooses, for `fn.ini`.
    pub fn to_text(&self) -> String {
        let flag = u8::from;
        let mut text = format!(
            "# Ferrum Navigator settings. Unknown or malformed lines are ignored, and the\n\
             # sections are only for reading. Open tabs and the like are in the state file.\n\
             version={VERSION}\n"
        );
        text.push_str("\n[General]\n");
        text.push_str("# 1: ask github.com once a day whether there is a newer version\n");
        text.push_str(&format!("update_check={}\n", flag(self.update_check)));
        text.push_str("# Dates this many seconds apart count as the same when comparing\n");
        text.push_str(&format!("compare_seconds={}\n", self.compare_seconds));
        self.copy.write(&mut text);

        text.push_str("\n[Display]\n");
        text.push_str(match self.theme {
            ThemeChoice::System => "theme=system\n",
            ThemeChoice::Light => "theme=light\n",
            ThemeChoice::Dark => "theme=dark\n",
        });
        text.push_str(&format!("font={}\n", self.font));
        let icons = Icons::NAMES.iter().find(|(icons, _)| *icons == self.icons);
        text.push_str("# none, generic, programs (original for programs only) or original\n");
        text.push_str(&format!("icons={}\n", icons.map_or("", |(_, name)| name)));
        for (key, on) in [
            ("function_keys", self.function_keys),
            ("programs_first", self.programs_first),
            ("full_names", self.full_names),
            ("fit_columns", self.fit_columns),
            ("folder_brackets", self.folder_brackets),
            ("lock_split", self.lock_split),
        ] {
            text.push_str(&format!("{key}={}\n", flag(on)));
        }

        text.push_str(
            "\n[File colors]\n\
             # Names with these extensions: the color in the Light theme, in Dark, extensions.\n\
             # The last line with an extension counts; * is for all others.\n",
        );
        text.push_str(&format!("{ALL_COLORS}\n"));
        for color in &self.extension_colors {
            text.push_str(&format!("color=#{:06x} ", color.light));
            if color.dark != color.light {
                text.push_str(&format!("#{:06x} ", color.dark));
            }
            text.push_str(&format!("{}\n", color.extensions.join(" ")));
        }

        text.push_str("\n[Programs]\n");
        text.push_str(&format!("editor={}\n", self.editor));
        text.push_str("# Folders of the programs for RAR archives: UnRAR unpacks, Rar packs\n");
        text.push_str(&format!("unrar={}\nrar={}\n", self.unrar, self.rar));
        text.push_str("# Unpacking more than this many GB, or files, asks first\n");
        text.push_str(&format!("unpack_ask_gb={}\n", self.unpack_ask_gb));
        text.push_str(&format!("unpack_ask_files={}\n", self.unpack_ask_files));

        text.push_str("\n[Shortcuts]\n# For example key.copy=F5, Ctrl+C; see SHORTCUTS.txt\n");
        for (action, chords) in &self.keys {
            text.push_str(&format!("key.{action}={chords}\n"));
        }

        text.push_str("\n[Multi-rename]\n");
        for preset in &self.rename_presets {
            text.push_str(&format!("rename_preset={}\n", preset.to_line()));
        }
        self.tuning.write(&mut text);
        text.push_str(&format!("\n{END}\n"));
        text
    }

    /// The servers, for `fn-remote.ini`.
    pub fn remote_to_text(&self) -> String {
        let mut text = format!(
            "# The connections of Ferrum Navigator. Passwords are never saved.\n\
             # Hosts in .ssh\\config are offered as well.\n\
             version={VERSION}\n\n[Connections]\n\
             # sftp=name | address | user | port | file of the private key | first folder\n\
             # The same with webdav= (HTTPS) and webdav-http= (not encrypted)\n"
        );
        for server in &self.servers {
            text.push_str(&format!("{}={}\n", server.protocol.key(), server.to_line()));
        }
        text.push_str(
            "\n[Trusted certificates]\n\
             # certificate=address:port | SHA-256 fingerprint\n",
        );
        for (place, print) in &self.certificates {
            text.push_str(&format!("certificate={place} | {print}\n"));
        }
        text.push_str(&format!("\n{END}\n"));
        text
    }

    /// Takes the servers from the text of that file. False when it is not
    /// complete.
    pub fn read_remote(&mut self, text: &str) -> bool {
        let Some(pairs) = pairs(text) else {
            return false;
        };
        self.servers.clear();
        self.certificates.clear();
        for (key, value) in pairs {
            if let Some(protocol) = Protocol::ALL.into_iter().find(|p| p.key() == key) {
                self.servers.extend(Server::parse(protocol, value));
            } else if key == "certificate"
                && let Some((place, print)) = value.split_once('|')
            {
                let print = print.trim().to_lowercase();
                self.certificates.push((place.trim().to_owned(), print));
            }
        }
        true
    }

    /// What the program remembers, for the state file. A new key here belongs
    /// into [`is_state`] too.
    pub fn state_to_text(&self) -> String {
        let mut text = format!(
            "# What Ferrum Navigator remembers by itself. The settings are in the other file.\n\
             version={VERSION}\n\n[Window]\n"
        );
        text.push_str(&format!("active={}\n", side_name(self.active)));
        text.push_str(&format!("split={:.3}\n", self.split));
        if let Some(w) = self.window {
            text.push_str(&format!(
                "window={} {} {} {} {}\n",
                w.x,
                w.y,
                w.width,
                w.height,
                u8::from(w.maximized)
            ));
        }
        for side in [Side::Left, Side::Right] {
            let panel = &self.panels[side.index()];
            let name = side_name(side);
            text.push_str(match side {
                Side::Left => "\n[Left panel]\n",
                Side::Right => "\n[Right panel]\n",
            });
            panel.write_tabs(&mut text, name);
            if !panel.columns.is_empty() {
                let widths: Vec<String> = panel.columns.iter().map(i32::to_string).collect();
                text.push_str(&format!("{name}.columns={}\n", widths.join(" ")));
            }
        }
        text.push_str("\n[Last used]\n");
        text.push_str(&format!("branch={}\n", self.branch));
        self.copy.write_state(&mut text);
        self.rename_typed.write(&mut text);
        for mask in self.sync_masks.iter().filter(|m| !m.contains(['\r', '\n'])) {
            text.push_str(&format!("sync_mask={mask}\n"));
        }
        for typed in &self.new_folders {
            text.push_str(&format!("new_folder={typed}\n"));
        }
        text.push_str("\n[New versions]\n");
        text.push_str(&format!("update_checked={}\n", self.update_checked));
        text.push_str(&format!("update_found={}\n", self.update_found));
        text.push_str(&format!("\n{END}\n"));
        text
    }
}

/// The keys and values of a complete file, in their order.
fn pairs(text: &str) -> Option<Vec<(&str, &str)>> {
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', '[']));
    let version = lines
        .next()?
        .strip_prefix("version=")?
        .parse::<u32>()
        .ok()?;
    if version == 0 {
        return None;
    }
    let mut pairs = Vec::new();
    for line in lines {
        if line == END {
            return Some(pairs);
        }
        if let Some((key, value)) = line.split_once('=') {
            pairs.push((key.trim(), value.trim()));
        }
    }
    None
}

/// Whether a key is in the state file.
fn is_state(key: &str) -> bool {
    matches!(
        key,
        "active"
            | "split"
            | "window"
            | "branch"
            | "sync_mask"
            | "new_folder"
            | "copy_show_advanced"
            | "packer"
            | "pack_level"
            | "copy_target"
            | "copy_type"
            | "update_checked"
            | "update_found"
    ) || ["left.", "right.", "rename_typed."]
        .iter()
        .any(|start| key.starts_with(start))
}

/// The program and parameters that open `file` in the editor. `template` is
/// a command line: a program, quoted if its path has spaces, then optional
/// arguments in which `%1` stands for the file. Without `%1` the file is
/// added at the end. An empty template means Notepad.
pub fn editor_command(template: &str, file: &Path) -> (String, String) {
    let template = template.trim();
    let quoted = format!("\"{}\"", file.display());
    if template.is_empty() {
        return ("notepad.exe".into(), quoted);
    }
    let (program, rest) = match template.strip_prefix('"') {
        Some(inner) => inner.split_once('"').unwrap_or((inner, "")),
        None => template.split_once(' ').unwrap_or((template, "")),
    };
    let rest = rest.trim();
    let params = if rest.contains("%1") {
        rest.replace("\"%1\"", "%1").replace("%1", &quoted)
    } else if rest.is_empty() {
        quoted
    } else {
        format!("{rest} {quoted}")
    };
    (program.to_string(), params)
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Left => "left",
        Side::Right => "right",
    }
}

fn parse_side(text: &str) -> Option<Side> {
    match text {
        "left" => Some(Side::Left),
        "right" => Some(Side::Right),
        _ => None,
    }
}

fn sort_key_name(key: SortKey) -> &'static str {
    match key {
        SortKey::Name => "name",
        SortKey::Extension => "ext",
        SortKey::Size => "size",
        SortKey::Modified => "modified",
        SortKey::Unsorted => "unsorted",
        // Only within a branch view, which is not saved.
        SortKey::Folder => "name",
    }
}

/// `<key> <asc|desc> <path>`; the path may contain spaces.
fn parse_tab(value: &str) -> Option<SavedTab> {
    let mut parts = value.splitn(3, ' ');
    let key = match parts.next()? {
        "name" => SortKey::Name,
        "ext" => SortKey::Extension,
        "size" => SortKey::Size,
        "modified" => SortKey::Modified,
        "unsorted" => SortKey::Unsorted,
        _ => return None,
    };
    let descending = match parts.next()? {
        "asc" => false,
        "desc" => true,
        _ => return None,
    };
    let location = PathBuf::from(parts.next()?.trim());
    if !location.is_absolute() {
        return None;
    }
    Some(SavedTab {
        location,
        sort: Sort { key, descending },
        tag: TabTag::default(),
    })
}

/// The name and size in points of a `font=` line. Either may be left out,
/// and a size nobody could read or fit counts as left out.
pub fn parse_font(value: &str) -> (Option<&str>, Option<f32>) {
    let value = value.trim();
    let (name, last) = value.rsplit_once([' ', ',']).unwrap_or(("", value));
    let (name, size) = match last.parse::<f32>() {
        Ok(size) => (name, (6.0..=36.0).contains(&size).then_some(size)),
        Err(_) => (value, None),
    };
    let name = name.trim_end_matches([' ', ',']);
    ((!name.is_empty()).then_some(name), size)
}

fn parse_extension_color(value: &str) -> Option<ExtensionColor> {
    let (first, rest) = value.split_once(char::is_whitespace)?;
    let light = parse_color(first)?;
    let (second, others) = rest
        .trim_start()
        .split_once(char::is_whitespace)
        .unwrap_or((rest, ""));
    let (dark, extensions) = match parse_color(second) {
        Some(dark) => (dark, others),
        None => (light, rest),
    };
    let extensions = words(extensions);
    (!extensions.is_empty()).then_some(ExtensionColor {
        light,
        dark,
        extensions,
    })
}

fn parse_window(value: &str) -> Option<WindowPlacement> {
    let numbers: Vec<i32> = value
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [x, y, width, height, maximized] = numbers[..] else {
        return None;
    };
    (width >= 200 && height >= 150).then_some(WindowPlacement {
        x,
        y,
        width,
        height,
        maximized: maximized != 0,
    })
}

/// Where settings live, and how they are read and written safely. Its path is
/// the one of `fn.ini`; the state file is beside it.
#[derive(Debug, Clone)]
pub struct SettingsFile {
    path: PathBuf,
}

/// What loading found.
#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    /// Set when a file was damaged: it was moved here and the backup (or the
    /// defaults) used instead.
    pub damaged: Option<PathBuf>,
}

impl SettingsFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The file to use: the one beside the program, which makes it portable,
    /// else the one in the user's profile. A file with the old name is
    /// renamed, or used as it is where that is not possible.
    pub fn find(program: Option<&Path>, profile: Option<&Path>) -> Self {
        if let Some(program) = program {
            let file = program.join(FILE_NAME);
            // Other programs may keep a file with the old name there.
            let ours = || {
                let text = fs::read_to_string(program.join(OLD_NAME)).unwrap_or_default();
                let mut lines = text.lines().map(str::trim);
                let first = lines.find(|line| !line.is_empty() && !line.starts_with('#'));
                first.is_some_and(|line| line.starts_with("version="))
            };
            if file.is_file() {
                return Self::new(file);
            }
            if ours() {
                return Self::renamed(program);
            }
        }
        match profile.or(program) {
            Some(folder) => Self::renamed(folder),
            None => Self::new(PathBuf::from(FILE_NAME)),
        }
    }

    /// The file in `folder`, after giving an old one its new name.
    fn renamed(folder: &Path) -> Self {
        let new = Self::new(folder.join(FILE_NAME));
        let old = Self::new(folder.join(OLD_NAME));
        if new.path.exists() {
            return new;
        }
        if old.path.is_file() && fs::rename(&old.path, &new.path).is_err() {
            return old;
        }
        if old.backup_path().is_file() && !new.backup_path().exists() {
            let _ = fs::rename(old.backup_path(), new.backup_path());
        }
        new
    }

    /// Goes on in another folder, with `settings` and what is known about
    /// synchronized folders. The old file stays, unless `leave` is set: beside
    /// the program it would be used again. After an error nothing has changed
    /// for the program.
    pub fn move_to(&self, folder: &Path, settings: &Settings, leave: bool) -> io::Result<Self> {
        let new = Self::new(folder.join(FILE_NAME));
        if new.path == self.path {
            new.save(settings)?;
            return Ok(new);
        }
        let from = self.path.with_file_name(SYNC);
        let mut copied = Vec::new();
        if let Ok(entries) = fs::read_dir(&from) {
            let to = folder.join(SYNC);
            fs::create_dir_all(&to)?;
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    fs::copy(entry.path(), to.join(entry.file_name()))?;
                    copied.push(entry.path());
                }
            }
        }
        // Last, as a file beside the program decides which one is used.
        new.save(settings)?;
        if leave {
            match fs::remove_file(&self.path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            let state = self.state_path();
            let remote = self.remote_path();
            let backups = [self.backup_path(), backup_of(&state), backup_of(&remote)];
            for file in backups.into_iter().chain([state, remote]) {
                let _ = fs::remove_file(file);
            }
            for file in copied {
                let _ = fs::remove_file(file);
            }
            // Only if nothing else is in it.
            let _ = fs::remove_dir(from);
        }
        Ok(new)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn folder(&self) -> &Path {
        self.path.parent().unwrap_or(&self.path)
    }

    /// `fn-state.ini` for `fn.ini`.
    pub fn state_path(&self) -> PathBuf {
        self.beside("-state")
    }

    /// `fn-remote.ini` for `fn.ini`.
    pub fn remote_path(&self) -> PathBuf {
        self.beside("-remote")
    }

    fn beside(&self, what: &str) -> PathBuf {
        let mut name = self.path.file_stem().unwrap_or_default().to_os_string();
        name.push(what);

        if let Some(ending) = self.path.extension() {
            name.push(".");
            name.push(ending);
        }
        self.path.with_file_name(name)
    }

    pub fn backup_path(&self) -> PathBuf {
        backup_of(&self.path)
    }

    /// The settings on disk now, without falling back or moving anything:
    /// used to keep preferences edited in the file while the app runs.
    pub fn read(&self) -> Option<Settings> {
        let text = fs::read_to_string(&self.path).ok()?;
        // `Err` while another instance is just replacing it.
        let beside = |path: PathBuf| match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && !backup_of(&path).exists() => {
                Ok(None)
            }
            Err(_) => Err(()),
        };
        let state = beside(self.state_path()).ok()?;
        let remote = beside(self.remote_path()).ok()?;
        let mut settings = Settings::parse(&text, state.as_deref())?;
        let whole = remote.is_none_or(|remote| settings.read_remote(&remote));
        whole.then_some(settings)
    }

    /// Reads the settings, falling back to the backups and then the defaults.
    /// Never fails: a damaged file is moved aside (`.damaged`) so the next
    /// save does not overwrite the evidence, and so it is not read again.
    pub fn load(&self) -> Loaded {
        let (own, damaged) = read_or_backup(&self.path);
        let (state, damaged_state) = read_or_backup(&self.state_path());
        let (remote, damaged_remote) = read_or_backup(&self.remote_path());
        // Without settings the state still counts.
        let own = own.unwrap_or_else(|| format!("version={VERSION}\n{END}\n"));
        let mut settings = Settings::parse(&own, state.as_deref()).unwrap_or_default();
        if let Some(remote) = remote {
            settings.read_remote(&remote);
        }
        Loaded {
            settings,
            damaged: damaged.or(damaged_state).or(damaged_remote),
        }
    }

    /// Writes the files, each only if something in it is new. The settings
    /// come last: a file from before there were several holds the rest as well,
    /// until that has its own.
    pub fn save(&self, settings: &Settings) -> io::Result<()> {
        replace(&self.state_path(), &settings.state_to_text())?;
        replace(&self.remote_path(), &settings.remote_to_text())?;
        replace(&self.path, &settings.to_text())
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn backup_of(path: &Path) -> PathBuf {
    sibling(path, ".bak")
}

/// The text of a complete file or else of its backup, and where a damaged one
/// was moved to.
fn read_or_backup(path: &Path) -> (Option<String>, Option<PathBuf>) {
    let read = |path: &Path| -> Result<Option<String>, ()> {
        match fs::read(path) {
            Ok(bytes) => String::from_utf8(bytes)
                .ok()
                .filter(|text| pairs(text).is_some())
                .map(Some)
                .ok_or(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(()),
        }
    };
    let mut damaged = None;
    match read(path) {
        Ok(Some(text)) => return (Some(text), None),
        Ok(None) => {}
        Err(()) => {
            let aside = sibling(path, ".damaged");
            if fs::rename(path, &aside).is_ok() {
                damaged = Some(aside);
            }
        }
    }
    (read(&backup_of(path)).ok().flatten(), damaged)
}

/// Writes a file: a temporary one first, flushed to disk, then the current
/// file becomes the backup and the new one takes its place. A failure at any
/// point leaves a readable file or backup behind.
fn replace(path: &Path, text: &str) -> io::Result<()> {
    let backup = backup_of(path);
    if fs::read(path).is_ok_and(|now| now == text.as_bytes()) {
        if !backup.exists() {
            fs::copy(path, backup)?;
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = sibling(path, ".tmp");
    {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    if path.exists() {
        fs::rename(path, backup)?;
    }
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Settings {
        let mut settings = Settings {
            active: Side::Right,
            split: 0.4,
            window: Some(WindowPlacement {
                x: -5,
                y: 10,
                width: 1200,
                height: 760,
                maximized: true,
            }),
            ..Settings::default()
        };
        settings.panels[0] = PanelSettings {
            tabs: vec![
                SavedTab {
                    location: PathBuf::from(r"C:\Program Files\Some App"),
                    sort: Sort::default(),
                    tag: TabTag {
                        name: Some("Apps & more".into()),
                        lock: TabLock::Folder,
                    },
                },
                SavedTab {
                    location: PathBuf::from(r"\\server\share"),
                    sort: Sort {
                        key: SortKey::Modified,
                        descending: true,
                    },
                    tag: TabTag {
                        name: None,
                        lock: TabLock::Home(PathBuf::from(r"\\server\share\my docs")),
                    },
                },
            ],
            active_tab: 1,
            columns: vec![60, 90, 140],
        };
        settings.theme = ThemeChoice::Dark;
        settings.font = "IBM Plex Mono 11".into();
        settings.function_keys = false;
        settings.programs_first = true;
        settings.full_names = true;
        settings.fit_columns = true;
        settings.folder_brackets = false;
        settings.lock_split = true;
        settings.new_folders = vec!["<1-3>part [C]".to_owned(), r"a\b".to_owned()];
        settings.copy.overwrite = Overwrite::Older;
        settings.copy.checked = vec!["verify", "sparse"];
        settings.copy.advanced = true;
        settings.copy.packer = Format::Seven;
        settings.copy.pack_level = 9;
        for typed in [r"D:\a\", r"E:\b c\", r"d:\A\"] {
            CopySettings::remember(&mut settings.copy.targets, typed);
        }
        assert_eq!(settings.copy.targets, [r"d:\A\", r"E:\b c\"]);
        for text in [" ", "a=b", "\"x\" ", " "] {
            Typed::remember(&mut settings.rename_typed.replaces, text);
        }
        assert_eq!(settings.rename_typed.replaces, [" ", "\"x\" ", "a=b"]);
        settings.rename_typed.masks = vec!["[C:3] [N]".to_owned()];
        settings.sync_masks = vec!["*.txt;*.md|x*".to_owned()];
        settings.copy.types = vec!["*.txt;*.md|x*".to_owned()];
        settings.unrar = r"D:\Some Folder\UnRAR\".into();
        settings.rar = r"E:\Rar".into();
        settings.unpack_ask_gb = 3;
        settings.unpack_ask_files = 7;
        settings.compare_seconds = 3601;
        settings.editor = r#""C:\Program Files\Notepad++\notepad++.exe" -n1 "%1""#.into();
        settings.keys = vec![
            ("edit_path".into(), "Alt+D, Ctrl+L".into()),
            ("filter".into(), String::new()),
        ];
        settings.extension_colors = vec![ExtensionColor {
            light: 0x00c0_4000,
            dark: 0x123456,
            extensions: vec!["exe".into(), "cmd".into()],
        }];
        settings.panels[1].tabs.push(SavedTab {
            location: PathBuf::from(r"D:\"),
            sort: Sort {
                key: SortKey::Extension,
                descending: false,
            },
            tag: TabTag::default(),
        });
        settings
    }

    #[test]
    fn the_file_beside_the_program_comes_first_and_old_names_go() {
        let root =
            crate::testing::temp_root().join(format!("ferrum-places-{}", std::process::id()));
        let (program, profile) = (root.join("program"), root.join("profile"));
        fs::create_dir_all(&program).unwrap();
        fs::create_dir_all(&profile).unwrap();
        let find = || SettingsFile::find(Some(&program), Some(&profile));
        assert_eq!(find().path(), profile.join("fn.ini"));

        // An old file keeps what is in it.
        fs::write(profile.join("settings.ini"), one_file(&sample())).unwrap();
        fs::write(profile.join("settings.ini.bak"), "before").unwrap();
        assert_eq!(find().load().settings, sample());
        assert!(!profile.join("settings.ini").exists());
        assert!(profile.join("fn.ini.bak").exists());

        // Somebody else's file is left alone; our own is used.
        fs::write(program.join("settings.ini"), "[Other]\nversion=3\n").unwrap();
        assert_eq!(find().path(), profile.join("fn.ini"));
        assert!(program.join("settings.ini").exists());
        fs::write(program.join("settings.ini"), "version=1\nend\n").unwrap();
        assert_eq!(find().path(), program.join("fn.ini"));
        assert!(!program.join("settings.ini").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn settings_move_with_the_memory_of_synchronized_folders() {
        let root = crate::testing::temp_root().join(format!("ferrum-moved-{}", std::process::id()));
        let (program, profile) = (root.join("program"), root.join("profile"));
        fs::create_dir_all(profile.join("sync")).unwrap();
        fs::create_dir_all(&program).unwrap();
        fs::write(profile.join("sync/pair"), "known").unwrap();
        let file = SettingsFile::new(profile.join("fn.ini"));
        file.save(&sample()).unwrap();
        let portable = file.move_to(&program, &sample(), false).unwrap();
        assert_eq!(portable.path(), program.join("fn.ini"));
        assert!(profile.join("fn.ini").exists() && profile.join("sync/pair").exists());
        assert!(program.join("fn-state.ini").exists());
        assert_eq!(fs::read(program.join("sync/pair")).unwrap(), b"known");

        // Back: nothing beside the program says that it is portable.
        fs::write(program.join("sync/pair"), "newer").unwrap();
        let back = portable
            .move_to(&profile, &Settings::default(), true)
            .unwrap();
        assert_eq!(back.load().settings, Settings::default());
        assert_eq!(fs::read(profile.join("sync/pair")).unwrap(), b"newer");
        assert_eq!(fs::read_dir(&program).unwrap().count(), 0);

        // A folder that cannot be written to.
        fs::write(root.join("file"), "").unwrap();
        assert!(back.move_to(&root.join("file"), &sample(), true).is_err());
        assert!(back.path().exists() && profile.join("sync/pair").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn files_of_tabs_round_trip() {
        let panels = sample().panels.map(|panel| PanelSettings {
            columns: Vec::new(),
            ..panel
        });
        let one = TabFile::One(panels[0].clone());
        let both = TabFile::Both(Box::new(panels));
        for file in [one, both] {
            let text = file.to_text();
            assert_eq!(TabFile::parse(&text), Some(file));
            assert_eq!(
                TabFile::parse(text.trim_end().trim_end_matches("end")),
                None
            );
        }
        assert_eq!(TabFile::parse("ferrum_tabs=1\nend\n"), None);
        assert_eq!(TabFile::parse("version=1\nend\n"), None);
    }

    #[test]
    fn text_round_trips() {
        let settings = sample();
        let (text, state) = (settings.to_text(), settings.state_to_text());
        assert_eq!(Settings::parse(&text, Some(&state)), Some(settings.clone()));
        // Each key is in the file it belongs to.
        assert!(pairs(&text).unwrap().iter().all(|(key, _)| !is_state(key)));
        assert!(pairs(&state).unwrap().iter().all(|(key, _)| is_state(key)));

        // One file, from before there were two; beside a state file, what it
        // remembers no longer counts.
        let old = one_file(&settings);
        assert_eq!(Settings::parse(&old, None), Some(settings.clone()));
        let fresh = Settings::default().state_to_text();
        let both = Settings::parse(&old, Some(&fresh)).unwrap();
        assert_eq!(both.panels, <[PanelSettings; 2]>::default());
        assert_eq!(both.font, settings.font);
    }

    /// As version 1.1 wrote it.
    fn one_file(settings: &Settings) -> String {
        let (text, state) = (settings.to_text(), settings.state_to_text());
        let state = state.replace("version=1\n", "");
        text.replace("\nend\n", &state)
    }

    #[test]
    fn an_old_file_becomes_two_and_only_what_is_new_is_written() {
        let file = SettingsFile::new(scratch("two").with_file_name("fn.ini"));
        let folder = file.folder().to_path_buf();
        fs::create_dir_all(&folder).unwrap();
        fs::write(file.path(), one_file(&sample())).unwrap();
        assert_eq!(file.read(), Some(sample()));
        let mut settings = file.load().settings;
        assert_eq!(settings, sample());
        file.save(&settings).unwrap();
        assert_eq!(file.state_path(), folder.join("fn-state.ini"));
        let text = || fs::read_to_string(file.path()).unwrap();
        let before = text();
        assert!(!before.contains("left.tab"));
        assert_eq!(file.load().settings, sample());

        // Another tab: the settings, and their backup, stay as they are.
        let backup = fs::read(file.backup_path()).unwrap();
        settings.panels[0].active_tab = 0;
        file.save(&settings).unwrap();
        assert_eq!(text(), before);
        assert_eq!(fs::read(file.backup_path()).unwrap(), backup);
        assert_eq!(file.read(), Some(settings.clone()));

        // A damaged state file costs no settings, and the other way round.
        fs::write(file.state_path(), "version=1\nleft.tab=na").unwrap();
        assert_eq!(file.read(), None);
        let loaded = file.load();
        assert_eq!(loaded.settings, sample(), "the state before");
        assert_eq!(loaded.damaged, Some(folder.join("fn-state.ini.damaged")));
        fs::write(file.path(), "rubbish").unwrap();
        fs::remove_file(file.backup_path()).unwrap();
        let loaded = file.load();
        assert_eq!(loaded.damaged, Some(folder.join("fn.ini.damaged")));
        assert_eq!(loaded.settings.font, "");
        assert_eq!(loaded.settings.panels, sample().panels);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn servers_have_a_file_of_their_own() {
        let file = SettingsFile::new(scratch("remote").with_file_name("fn.ini"));
        let folder = file.folder().to_path_buf();
        fs::create_dir_all(&folder).unwrap();
        // As the versions before had them.
        fs::write(file.path(), "version=1\nserver=Web | web | ann | 22\nend\n").unwrap();
        let mut settings = file.load().settings;
        assert_eq!(settings.servers.len(), 1);
        let nas = Server::parse(Protocol::Webdav, "NAS | nas | bob | 5006 | | /home");
        settings.servers.extend(nas);
        let trusted = ("nas:5006".to_owned(), "ab12".to_owned());
        settings.certificates.push(trusted);
        file.save(&settings).unwrap();
        assert_eq!(file.remote_path(), folder.join("fn-remote.ini"));
        let own = fs::read_to_string(file.path()).unwrap();
        assert!(!own.contains("Web |") && !own.contains("server="), "{own}");
        let remote = fs::read_to_string(file.remote_path()).unwrap();
        assert!(remote.contains("\nwebdav=NAS | nas | bob | 5006 |  | /home\n"));
        assert_eq!(file.read(), Some(settings.clone()));
        assert_eq!(file.load().settings, settings);

        // Without its end it is not used, and the backup counts.
        fs::copy(file.remote_path(), backup_of(&file.remote_path())).unwrap();
        fs::write(file.remote_path(), "version=1\nsftp=a | b").unwrap();
        assert_eq!(file.read(), None);
        let loaded = file.load();
        assert_eq!(loaded.settings, settings);
        assert_eq!(loaded.damaged, Some(folder.join("fn-remote.ini.damaged")));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_font_is_a_name_and_a_size() {
        assert_eq!(
            parse_font("IBM Plex Mono 11"),
            (Some("IBM Plex Mono"), Some(11.0))
        );
        assert_eq!(parse_font("Consolas, 10.5"), (Some("Consolas"), Some(10.5)));
        assert_eq!(parse_font("Cascadia Mono"), (Some("Cascadia Mono"), None));
        assert_eq!(parse_font("12"), (None, Some(12.0)));
        assert_eq!(parse_font("Consolas 500"), (Some("Consolas"), None));
        assert_eq!(parse_font(" "), (None, None));
    }

    #[test]
    fn the_palette_of_1_0_is_the_dark_theme() {
        let settings = Settings::parse("version=1\ntheme=navigator\nend\n", None).unwrap();
        assert_eq!(settings.theme, ThemeChoice::Dark);
    }

    #[test]
    fn the_one_folder_of_1_2_is_for_both_programs() {
        let read = |lines: &str| {
            let text = format!("version=1\n{lines}\nend\n");
            let settings = Settings::parse(&text, None).unwrap();
            (settings.unrar, settings.rar)
        };
        let both = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(read(r"winrar=D:\W"), both(r"D:\W", r"D:\W"));
        assert_eq!(read("unrar=U\nrar=R\nwinrar=W"), both("U", "R"));
        assert_eq!(read("unrar=U\nrar="), both("U", ""));
    }

    #[test]
    fn malformed_and_unknown_lines_are_ignored() {
        let text = "version=1\nactive=middle\nsplit=7\nwindow=1 2 3\ntheme=neon\ncolor=red exe\n\
                    color=#12345 exe\ncolor=#123456\ncolor=#00FF00 .Rs TXT\nleft.tab=name asc relative\n\
                    left.tab=bogus asc C:\\x\nleft.tab=name asc C:\\ok\nleft.columns=60 x 90\n\
                    future.key=1\nno equals sign\nend\n";
        let settings = Settings::parse(text, None).unwrap();
        assert_eq!(settings.active, Side::Left);
        assert_eq!(settings.split, 0.5);
        assert_eq!(settings.window, None);
        assert_eq!(settings.panels[0].tabs.len(), 1);
        assert_eq!(settings.panels[0].columns, Vec::<i32>::new());
        assert_eq!(settings.theme, ThemeChoice::System);
        // Added to the standard ones, as in version 1.1.
        let standard = ExtensionColor::standard();
        assert_eq!(settings.extension_colors[..standard.len()], standard);
        assert_eq!(
            settings.extension_colors[standard.len()..],
            [ExtensionColor {
                light: 0x00ff00,
                dark: 0x00ff00,
                extensions: vec!["rs".into(), "txt".into()],
            }]
        );
    }

    #[test]
    fn incomplete_text_is_rejected() {
        let text = sample().to_text();
        let torn = &text[..text.len() / 2];
        assert_eq!(Settings::parse(torn, None), None);
        assert_eq!(
            Settings::parse("left.tab=name asc C:\\\nend\n", None),
            None,
            "no version"
        );
        assert_eq!(Settings::parse("", None), None);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = crate::testing::temp_root()
            .join(format!("ferrum-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("settings.ini")
    }

    #[test]
    fn save_keeps_a_backup_and_loads_back() {
        let file = SettingsFile::new(scratch("save"));
        assert_eq!(file.load().settings, Settings::default(), "no file yet");
        let mut first = sample();
        file.save(&first).unwrap();
        first.split = 0.6;
        file.save(&first).unwrap();
        let loaded = file.load();
        assert_eq!(loaded.settings, first);
        assert!(loaded.damaged.is_none());
        let text = |path: &Path| fs::read_to_string(path).unwrap();
        let state = text(&backup_of(&file.state_path()));
        let backup = Settings::parse(&text(file.path()), Some(&state)).unwrap();
        assert_eq!(backup.split, 0.4, "the previous save is the backup");
        let _ = fs::remove_dir_all(file.path().parent().unwrap());
    }

    #[test]
    fn a_damaged_file_is_moved_aside_and_the_backup_used() {
        let file = SettingsFile::new(scratch("damaged"));
        let good = sample();
        file.save(&good).unwrap();
        file.save(&good).unwrap(); // now also the backup
        fs::write(file.path(), b"version=1\nleft.tab=name asc C:\\").unwrap(); // torn
        let loaded = file.load();
        assert_eq!(loaded.settings, good);
        let aside = loaded.damaged.expect("moved aside");
        assert!(aside.exists() && !file.path().exists());

        // Without a usable backup: defaults.
        fs::remove_file(file.state_path()).unwrap();
        fs::remove_file(backup_of(&file.state_path())).unwrap();
        fs::write(file.path(), [0xff, 0xfe, 0x00]).unwrap();
        fs::remove_file(file.backup_path()).unwrap();
        let loaded = file.load();
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.damaged.is_some());
        let _ = fs::remove_dir_all(file.path().parent().unwrap());
    }
}

#[cfg(test)]
mod editor_tests {
    use super::*;

    #[test]
    fn editor_command_quotes_the_file_and_places_it() {
        let file = Path::new(r"C:\My Files\a.txt");
        let run = |t: &str| editor_command(t, file);
        assert_eq!(
            run(""),
            ("notepad.exe".into(), r#""C:\My Files\a.txt""#.into())
        );
        assert_eq!(
            run("code"),
            ("code".into(), r#""C:\My Files\a.txt""#.into())
        );
        assert_eq!(
            run(r#""C:\Program Files\Notepad++\notepad++.exe" -multiInst"#),
            (
                r"C:\Program Files\Notepad++\notepad++.exe".into(),
                r#"-multiInst "C:\My Files\a.txt""#.into()
            )
        );
        assert_eq!(
            run(r#"vim -- "%1""#),
            ("vim".into(), r#"-- "C:\My Files\a.txt""#.into())
        );
        assert_eq!(
            run("ed %1 -x"),
            ("ed".into(), r#""C:\My Files\a.txt" -x"#.into())
        );
    }
}
