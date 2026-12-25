//! The settings file: open tabs, column widths and window placement.
//!
//! A plain `key=value` text file, readable and editable by hand. Unknown
//! keys and malformed values are ignored, so a newer or hand-edited file
//! still loads. Saving writes a temporary file and renames it into place,
//! keeping the previous file as a backup; a file that is unreadable or
//! lacks the closing `end` line (a torn write) is moved aside and the
//! backup is used instead.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::loader::Side;
use crate::rename::Preset;
use crate::sort::{Sort, SortKey};

const VERSION: u32 = 1;
const END: &str = "end";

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
    /// `key.<action>=<chords>` overrides, in file order (see `keymap`).
    pub keys: Vec<(String, String)>,
    pub extension_colors: Vec<ExtensionColor>,
    /// Command line for F4; empty means Notepad. See [`editor_command`].
    pub editor: String,
    /// The folder of WinRAR, which unpacks RAR archives.
    pub winrar: String,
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

/// `color=#rrggbb ext ext …`: names with these extensions use the color.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionColor {
    /// 0xRRGGBB.
    pub rgb: u32,
    /// Lower case, without the dot.
    pub extensions: Vec<String>,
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
            editor: String::new(),
            winrar: String::new(),
            unpack_ask_gb: 10,
            unpack_ask_files: 100_000,
            compare_seconds: 2,
            update_check: false,
            update_checked: 0,
            update_found: String::new(),
            branch: String::new(),
            rename_presets: Vec::new(),
            keys: Vec::new(),
            extension_colors: Vec::new(),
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
}

impl Settings {
    /// Reads settings text. `None` when the text is not a complete settings
    /// file (no version line or no `end` line).
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let version = lines
            .next()?
            .strip_prefix("version=")?
            .parse::<u32>()
            .ok()?;
        if version == 0 {
            return None;
        }
        let mut settings = Settings::default();
        let mut complete = false;
        for line in lines {
            if line == END {
                complete = true;
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            settings.apply(key.trim(), value.trim());
        }
        complete.then_some(settings)
    }

    fn apply(&mut self, key: &str, value: &str) {
        match key {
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
            "font" => value.clone_into(&mut self.font),
            "editor" => value.clone_into(&mut self.editor),
            "winrar" => value.clone_into(&mut self.winrar),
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
            "color" => self.extension_colors.extend(parse_extension_color(value)),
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
                    "tab" => panel.tabs.extend(parse_tab(value)),
                    "active_tab" => panel.active_tab = value.parse().unwrap_or(0),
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

    pub fn to_text(&self) -> String {
        let mut text =
            String::from("# Ferrum Navigator settings. Unknown or malformed lines are ignored.\n");
        text.push_str(&format!("version={VERSION}\n"));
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
        text.push_str(match self.theme {
            ThemeChoice::System => "theme=system\n",
            ThemeChoice::Light => "theme=light\n",
            ThemeChoice::Dark => "theme=dark\n",
        });
        text.push_str(&format!("font={}\n", self.font));
        text.push_str(&format!("function_keys={}\n", u8::from(self.function_keys)));
        text.push_str(&format!(
            "programs_first={}\n",
            u8::from(self.programs_first)
        ));
        text.push_str(&format!("editor={}\n", self.editor));
        text.push_str(&format!("winrar={}\n", self.winrar));
        text.push_str(&format!("unpack_ask_gb={}\n", self.unpack_ask_gb));
        text.push_str(&format!("unpack_ask_files={}\n", self.unpack_ask_files));
        text.push_str(&format!("compare_seconds={}\n", self.compare_seconds));
        text.push_str(&format!("update_check={}\n", u8::from(self.update_check)));
        text.push_str(&format!("update_checked={}\n", self.update_checked));
        text.push_str(&format!("update_found={}\n", self.update_found));
        text.push_str(&format!("branch={}\n", self.branch));
        for preset in &self.rename_presets {
            text.push_str(&format!("rename_preset={}\n", preset.to_line()));
        }
        for color in &self.extension_colors {
            text.push_str(&format!(
                "color=#{:06x} {}\n",
                color.rgb,
                color.extensions.join(" ")
            ));
        }
        for (action, chords) in &self.keys {
            text.push_str(&format!("key.{action}={chords}\n"));
        }
        for side in [Side::Left, Side::Right] {
            let panel = &self.panels[side.index()];
            let name = side_name(side);
            for tab in &panel.tabs {
                text.push_str(&format!(
                    "{name}.tab={} {} {}\n",
                    sort_key_name(tab.sort.key),
                    if tab.sort.descending { "desc" } else { "asc" },
                    tab.location.display()
                ));
            }
            text.push_str(&format!("{name}.active_tab={}\n", panel.active_tab));
            if !panel.columns.is_empty() {
                let widths: Vec<String> = panel.columns.iter().map(i32::to_string).collect();
                text.push_str(&format!("{name}.columns={}\n", widths.join(" ")));
            }
        }
        text.push_str(END);
        text.push('\n');
        text
    }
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
    let mut parts = value.split_whitespace();
    let hex = parts.next()?.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    let extensions: Vec<String> = parts
        .map(|ext| ext.trim_start_matches('.').to_lowercase())
        .filter(|ext| !ext.is_empty())
        .collect();
    (!extensions.is_empty()).then_some(ExtensionColor { rgb, extensions })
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

/// Where settings live, and how they are read and written safely.
#[derive(Debug, Clone)]
pub struct SettingsFile {
    path: PathBuf,
}

/// What loading found.
#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    /// Set when the file was damaged: it was moved here and the backup (or
    /// the defaults) used instead.
    pub damaged: Option<PathBuf>,
}

impl SettingsFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn sibling(&self, suffix: &str) -> PathBuf {
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(suffix);
        self.path.with_file_name(name)
    }

    pub fn backup_path(&self) -> PathBuf {
        self.sibling(".bak")
    }

    /// The settings on disk now, without falling back or moving anything:
    /// used to keep preferences edited in the file while the app runs.
    pub fn read(&self) -> Option<Settings> {
        let text = fs::read_to_string(&self.path).ok()?;
        Settings::parse(&text)
    }

    /// Reads the settings, falling back to the backup and then the defaults.
    /// Never fails: a damaged file is moved aside (`.damaged`) so the next
    /// save does not overwrite the evidence, and so it is not read again.
    pub fn load(&self) -> Loaded {
        let read = |path: &Path| -> Result<Option<Settings>, ()> {
            match fs::read(path) {
                Ok(bytes) => String::from_utf8(bytes)
                    .ok()
                    .and_then(|text| Settings::parse(&text))
                    .map(Some)
                    .ok_or(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(()),
            }
        };
        let mut damaged = None;
        match read(&self.path) {
            Ok(Some(settings)) => return Loaded { settings, damaged },
            Ok(None) => {}
            Err(()) => {
                let aside = self.sibling(".damaged");
                if fs::rename(&self.path, &aside).is_ok() {
                    damaged = Some(aside);
                }
            }
        }
        let settings = match read(&self.backup_path()) {
            Ok(Some(settings)) => settings,
            _ => Settings::default(),
        };
        Loaded { settings, damaged }
    }

    /// Writes the settings: a temporary file first, flushed to disk, then
    /// the current file becomes the backup and the new one takes its place.
    /// A failure at any point leaves a readable file or backup behind.
    pub fn save(&self, settings: &Settings) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = self.sibling(".tmp");
        {
            let mut file = fs::File::create(&temporary)?;
            file.write_all(settings.to_text().as_bytes())?;
            file.sync_all()?;
        }
        if self.path.exists() {
            fs::rename(&self.path, self.backup_path())?;
        }
        fs::rename(&temporary, &self.path)
    }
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
                },
                SavedTab {
                    location: PathBuf::from(r"\\server\share"),
                    sort: Sort {
                        key: SortKey::Modified,
                        descending: true,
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
        settings.winrar = r"D:\Some Folder\WinRAR\".into();
        settings.unpack_ask_gb = 3;
        settings.unpack_ask_files = 7;
        settings.compare_seconds = 3601;
        settings.editor = r#""C:\Program Files\Notepad++\notepad++.exe" -n1 "%1""#.into();
        settings.keys = vec![
            ("edit_path".into(), "Alt+D, Ctrl+L".into()),
            ("filter".into(), String::new()),
        ];
        settings.extension_colors = vec![ExtensionColor {
            rgb: 0x00c0_4000,
            extensions: vec!["exe".into(), "cmd".into()],
        }];
        settings.panels[1].tabs.push(SavedTab {
            location: PathBuf::from(r"D:\"),
            sort: Sort {
                key: SortKey::Extension,
                descending: false,
            },
        });
        settings
    }

    #[test]
    fn text_round_trips() {
        let settings = sample();
        assert_eq!(Settings::parse(&settings.to_text()), Some(settings));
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
        let settings = Settings::parse("version=1\ntheme=navigator\nend\n").unwrap();
        assert_eq!(settings.theme, ThemeChoice::Dark);
    }

    #[test]
    fn malformed_and_unknown_lines_are_ignored() {
        let text = "version=1\nactive=middle\nsplit=7\nwindow=1 2 3\ntheme=neon\ncolor=red exe\n\
                    color=#12345 exe\ncolor=#123456\ncolor=#00FF00 .Rs TXT\nleft.tab=name asc relative\n\
                    left.tab=bogus asc C:\\x\nleft.tab=name asc C:\\ok\nleft.columns=60 x 90\n\
                    future.key=1\nno equals sign\nend\n";
        let settings = Settings::parse(text).unwrap();
        assert_eq!(settings.active, Side::Left);
        assert_eq!(settings.split, 0.5);
        assert_eq!(settings.window, None);
        assert_eq!(settings.panels[0].tabs.len(), 1);
        assert_eq!(settings.panels[0].columns, Vec::<i32>::new());
        assert_eq!(settings.theme, ThemeChoice::System);
        assert_eq!(
            settings.extension_colors,
            vec![ExtensionColor {
                rgb: 0x00ff00,
                extensions: vec!["rs".into(), "txt".into()],
            }]
        );
    }

    #[test]
    fn incomplete_text_is_rejected() {
        let text = sample().to_text();
        let torn = &text[..text.len() / 2];
        assert_eq!(Settings::parse(torn), None);
        assert_eq!(
            Settings::parse("left.tab=name asc C:\\\nend\n"),
            None,
            "no version"
        );
        assert_eq!(Settings::parse(""), None);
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
        let backup = Settings::parse(&fs::read_to_string(file.backup_path()).unwrap()).unwrap();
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
