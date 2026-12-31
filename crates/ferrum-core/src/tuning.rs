//! Sizes, times, colors and lists of extensions that are a matter of taste.
//! They are only in the settings file, each with a line that says what it is;
//! the window with the settings has the common ones.
//!
//! What is read deep inside of loops or by worker threads has to be at hand
//! everywhere, so there is one set for the process: [`set`] replaces it and
//! [`get`] is as cheap as reading a variable.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::panel::icon_kind::IconKind;

macro_rules! numbers {
    ($($name:ident = $default:literal, $low:literal ..= $high:literal, $about:literal;)*) => {
        /// The numbers, by their names in the settings file.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Numbers {
            $(#[doc = $about] pub $name: u64,)*
        }

        impl Default for Numbers {
            fn default() -> Self {
                Self { $($name: $default,)* }
            }
        }

        impl Numbers {
            /// Returns whether there is such a number. One that is out of
            /// its range changes nothing.
            fn read(&mut self, key: &str, value: &str) -> bool {
                match key {
                    $(stringify!($name) => {
                        let value = value.parse().ok().filter(|v| ($low..=$high).contains(v));
                        self.$name = value.unwrap_or(self.$name);
                    })*
                    _ => return false,
                }
                true
            }

            fn write(&self, text: &mut String) {
                $(text.push_str(&format!(
                    "# {} ({} to {})\n{}={}\n",
                    $about, $low, $high, stringify!($name), self.$name
                ));)*
            }
        }
    };
}

numbers! {
    start_width = 1200, 320..=10000, "Width of the window at the very first start";
    start_height = 760, 200..=10000, "Height of the window at the very first start";
    splitter_width = 6, 2..=40, "Width of the separator between the panels";
    drive_row_percent = 85, 60..=200, "Height of the drive button, in percent of the path bar";
    hold_ms = 500, 100..=5000, "How long the right button is held for the menu of Explorer, in ms";
    quick_view_ms = 100, 0..=5000, "How long the cursor rests before the quick view follows, in ms";
    folder_wait_ms = 300, 0..=5000, "How long the old list stays while a folder is read, in ms";
    drive_answer_ms = 50, 10..=5000, "How long a slow drive is waited for, in ms";
    first_rows = 256, 1..=100000, "Files read before the first ones are shown";
    more_rows = 4096, 1..=100000, "Files read between updates of the list after that";
    rows_ms = 50, 1..=5000, "The list is updated at least this often while it is read, in ms";
    watch_quiet_ms = 50, 1..=5000, "Pause in the changes of a folder before they are shown, in ms";
    watch_most_ms = 300, 1..=10000, "Longest wait for such a pause, in ms";
    history_length = 64, 1..=1000, "Folders remembered for Back and Forward";
    typed_length = 20, 1..=1000, "Names, masks and targets remembered from before";
    icon_cache = 200000, 100..=10000000, "Original icons kept for a panel";
    icon_queue = 1024, 16..=100000, "Original icons waited for at a time";
    archives_open = 4, 1..=100, "Archives kept open";
    archive_view_mb = 256, 1..=2000, "Largest file viewed inside of an archive, in MB";
    archive_progress_ms = 250, 20..=5000, "Update of the progress of reading an archive, in ms";
    transfer_update_ms = 100, 20..=5000, "Update of the window of a transfer, in ms";
    transfer_quiet_ms = 400, 0..=10000, "Shorter transfers show no window, in ms";
    transfer_guard_ms = 600, 0..=5000, "Keys typed ahead do not answer a new question, in ms";
    transfer_problems = 8, 1..=100, "Problems listed in one message";
    transfer_settling = 4, 1..=64, "Moved files that are finished while the next one is copied";
    files_at_once = 3, 1..=8, "Files copied at a time from and to servers";
    transfers_at_once = 2, 1..=8, "Transfers of the queue at a time, if they go from or to servers";
    background_update_ms = 300, 20..=5000, "Update of the list of transfers, in ms";
    speed_seconds = 2, 1..=60, "The speed shown is the one of the last seconds";
    time_left_seconds = 12, 1..=600, "The time left is reckoned from the last seconds";
    same_time_seconds = 2, 0..=3600, "A copy may be this much older or newer than its source, in seconds";
    new_folders_most = 1000, 1..=100000, "Folders made at once with F7";
    preview_rows = 2000, 1..=1000000, "Multi-rename: more files than this are previewed after a pause";
    picture_mb = 1024, 64..=16000, "Viewer: most memory for one picture; a larger one is shown less sharp, in MB";
    tab_width = 8, 1..=32, "Viewer: width of a tab character";
    update_hours = 24, 1..=8760, "Pause between looking for new versions, in hours";
}

macro_rules! colors {
    ($($name:ident = $light:literal, $dark:literal, $about:literal;)*) => {
        /// The colors (0xRRGGBB) of a theme, by their names in the settings
        /// file.
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct Colors {
            $(#[doc = $about] pub $name: u32,)*
        }

        impl Colors {
            pub fn light() -> Self {
                Self { $($name: $light,)* }
            }

            pub fn dark() -> Self {
                Self { $($name: $dark,)* }
            }

            fn read(&mut self, key: &str, value: &str) {
                let Some(color) = parse_color(value) else {
                    return;
                };
                match key {
                    $(stringify!($name) => self.$name = color,)*
                    _ => {}
                }
            }
        }

        fn write_colors([light, dark]: &[Colors; 2], text: &mut String) {
            $(text.push_str(&format!(
                "# {}\nlight.{name}=#{:06x}\ndark.{name}=#{:06x}\n",
                $about, light.$name, dark.$name, name = stringify!($name)
            ));)*
        }
    };
}

colors! {
    ground = 0xECECEC, 0x141718, "Ground of the lists and fields";
    text = 0x000000, 0xFFFFFF, "Text on it, and folders";
    hidden = 0x5C5C5C, 0x909090, "Hidden and system files";
    marked = 0xB80000, 0xEDD400, "Marked files";
    cursor = 0x00AAAA, 0x008383, "The cursor";
    cursor_text = 0x000000, 0x000000, "Names under the cursor";
    cursor_marked = 0x800000, 0xEDD400, "Marked names under the cursor";
    path = 0xECECEC, 0x141718, "Ground of the path of the active panel";
    path_text = 0x000000, 0xFFFFFF, "The path of the active panel";
    bar = 0xDADADA, 0x2A2F31, "Ground of the windows, bars and buttons";
    bar_text = 0x000000, 0xD8DCDE, "Text on it";
    line = 0xB0B0B0, 0x505258, "Frames and lines";
    warning = 0xC24E00, 0xFFA640, "Questions that need a thought";
    danger = 0xB80000, 0xFF7070, "Questions about what cannot be undone";
    icon_folder = 0xD29500, 0xE0B040, "Icons of folders and archives";
    icon_file = 0x000000, 0xFFFFFF, "The other icons";
    speed = 0x06B025, 0x06B025, "Progress bar: the speed";
    done = 0xA8E6A6, 0xA8E6A6, "Progress bar: above the speed";
    problem = 0xC00000, 0xFF8080, "Differences that need a decision, and bad names";
    to_right = 0x007000, 0x5CD65C, "Synchronizing: copied to the right";
    to_left = 0x0030D0, 0x66B2FF, "Synchronizing: copied to the left";
    deleted = 0x900090, 0xF090F0, "Synchronizing: deleted";
    skipped = 0x606060, 0xA0A0A0, "Synchronizing: skipped";
}

/// `#rrggbb` as 0xRRGGBB.
pub fn parse_color(text: &str) -> Option<u32> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Lists of words, by their names in the settings file (`list.<name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lists {
    pub programs: Vec<String>,
    pub own_icon: Vec<String>,
    pub stored: Vec<String>,
    pub small_words: Vec<String>,
}

const LISTS: [(&str, &str, &str); 4] = [
    (
        "programs",
        "Extensions of files that can be run: \"Executable files on top\"",
        "exe com scr appref-ms appimage msc bat cmd ps1 sh bash zsh fish nu csh ksh vbs wsf jse \
         ahk au3 lnk pif msi msix msixbundle appx appxbundle",
    ),
    (
        "own_icon",
        "Extensions of files that each have an icon of their own",
        "exe lnk ico url cur ani scr cpl msc appref-ms website pif",
    ),
    (
        "stored",
        "Extensions of files that are packed already: ZIP stores them as they are",
        "zip 7z rar gz bz2 xz zst cab jar docx xlsx pptx jpg jpeg png gif webp mp3 m4a ogg mp4 \
         mkv mov avi",
    ),
    (
        "small_words",
        "Multi-rename: words that stay small in titles",
        "a an and as at but by for from if in into nor of off on onto or over so the to up with",
    ),
];

impl Default for Lists {
    fn default() -> Self {
        let [programs, own_icon, stored, small_words] = LISTS.map(|(_, _, list)| words(list));
        Self {
            programs,
            own_icon,
            stored,
            small_words,
        }
    }
}

impl Lists {
    fn all(&mut self) -> [&mut Vec<String>; 4] {
        [
            &mut self.programs,
            &mut self.own_icon,
            &mut self.stored,
            &mut self.small_words,
        ]
    }

    fn read(&mut self, key: &str, value: &str) {
        for ((name, ..), list) in LISTS.iter().zip(self.all()) {
            if *name == key {
                *list = words(value);
            }
        }
    }

    fn write(&self, text: &mut String) {
        for ((name, about, _), list) in LISTS.iter().zip(self.clone().all()) {
            text.push_str(&format!("# {about}\nlist.{name}={}\n", list.join(" ")));
        }
    }
}

/// Words in lower case, without a dot before them.
pub fn words(text: &str) -> Vec<String> {
    text.split([' ', '\t', ',', ';'])
        .map(|word| word.trim_start_matches("*.").trim_start_matches('.'))
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Offered for "Only files of this type" when copying.
const FILTERS: [(&str, &str); 6] = [
    (
        "Documents",
        "*.txt;*.md;*.pdf;*.doc;*.docx;*.odt;*.rtf;*.xls;*.xlsx;*.ods;*.csv;*.ppt;*.pptx",
    ),
    (
        "Pictures",
        "*.jpg;*.jpeg;*.png;*.gif;*.bmp;*.tif;*.tiff;*.webp;*.heic;*.svg",
    ),
    (
        "Music and video",
        "*.mp3;*.flac;*.wav;*.m4a;*.ogg;*.mp4;*.mkv;*.avi;*.mov;*.webm",
    ),
    (
        "Archives",
        "*.zip;*.rar;*.7z;*.tar;*.gz;*.tgz;*.bz2;*.xz;*.zst",
    ),
    ("Programs", "*.exe;*.dll;*.msi;*.bat;*.cmd;*.ps1;*.com"),
    ("All but temporary files", "|*.tmp;*.bak;*.old;~*"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tuning {
    pub numbers: Numbers,
    /// For the Light theme and for Dark.
    pub colors: [Colors; 2],
    pub lists: Lists,
    /// Names and masks.
    pub filters: Vec<(String, String)>,
    /// The kinds of files with an icon of their own among the generic ones.
    pub kinds: HashMap<String, IconKind>,
}

impl Default for Tuning {
    fn default() -> Self {
        let mut kinds = HashMap::new();
        for (kind, _, extensions) in IconKind::EXTENSIONS {
            kinds.extend(words(extensions).into_iter().map(|ext| (ext, kind)));
        }
        Self {
            numbers: Numbers::default(),
            colors: [Colors::light(), Colors::dark()],
            lists: Lists::default(),
            filters: FILTERS
                .map(|(name, masks)| (name.to_owned(), masks.to_owned()))
                .to_vec(),
            kinds,
        }
    }
}

impl Tuning {
    /// Reads one line of the settings. False when it is not about this.
    pub(crate) fn read(&mut self, key: &str, value: &str) -> bool {
        match key.split_once('.') {
            None if key == "copy_filter" => {
                if let Some((name, masks)) = value.split_once(':') {
                    let filter = (name.trim().to_owned(), masks.trim().to_owned());
                    self.filters.push(filter);
                }
            }
            None => return self.numbers.read(key, value),
            Some(("light", key)) => self.colors[0].read(key, value),
            Some(("dark", key)) => self.colors[1].read(key, value),
            Some(("list", key)) => self.lists.read(key, value),
            Some(("icon", key)) => {
                let named = IconKind::EXTENSIONS
                    .iter()
                    .find(|(_, name, _)| *name == key);
                if let Some(&(kind, ..)) = named {
                    self.kinds.retain(|_, of| *of != kind);
                    let now = words(value).into_iter().map(|ext| (ext, kind));
                    self.kinds.extend(now);
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn write(&self, text: &mut String) {
        text.push_str(
            "\n[Fine-tuning]\n# The program needs none of this changed. Delete a line to have its standard\n\
             # value back.\n",
        );
        self.numbers.write(text);
        text.push_str("\n[Theme colors]\n");
        write_colors(&self.colors, text);
        text.push_str("\n[Lists]\n");
        self.lists.write(text);
        text.push_str(
            "# \"Only files of this type\" when copying: a name, then masks; | excludes\n",
        );
        for (name, masks) in &self.filters {
            text.push_str(&format!("copy_filter={name}: {masks}\n"));
        }
        text.push_str("# Which generic icon files with these extensions have\n");
        for (kind, name, standard) in IconKind::EXTENSIONS {
            // In the order of the standard list, then what was added.
            let is = |ext: &String| self.kinds.get(ext) == Some(&kind);
            let mut list: Vec<String> = words(standard).into_iter().filter(is).collect();
            let mut added: Vec<String> = self.kinds.keys().filter(|ext| is(ext)).cloned().collect();
            added.retain(|ext| !list.contains(ext));
            added.sort();
            list.append(&mut added);
            text.push_str(&format!("icon.{name}={}\n", list.join(" ")));
        }
    }
}

static NOW: RwLock<Option<&'static Tuning>> = RwLock::new(None);
/// Counts the changes, so that threads know when to look again.
static CHANGES: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static SEEN: Cell<(u64, Option<&'static Tuning>)> = const { Cell::new((0, None)) };
}

/// What is in effect.
pub fn get() -> &'static Tuning {
    let changes = CHANGES.load(Ordering::Acquire);
    if let (seen, Some(tuning)) = SEEN.get()
        && seen == changes
    {
        return tuning;
    }
    let now = *NOW.read().unwrap_or_else(|e| e.into_inner());
    let tuning = now.unwrap_or_else(|| {
        let mut now = NOW.write().unwrap_or_else(|e| e.into_inner());
        now.get_or_insert_with(|| Box::leak(Box::default()))
    });
    SEEN.set((changes, Some(tuning)));
    tuning
}

/// Puts `tuning` into effect. What was before is never freed, as anything may
/// still refer to it: that is some KB for each change of the settings.
pub fn set(tuning: &Tuning) {
    if get() == tuning {
        return;
    }
    let new: &'static Tuning = Box::leak(Box::new(tuning.clone()));
    *NOW.write().unwrap_or_else(|e| e.into_inner()) = Some(new);
    CHANGES.fetch_add(1, Ordering::Release);
}

pub fn numbers() -> &'static Numbers {
    &get().numbers
}

pub fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_again() {
        let mut tuning = Tuning::default();
        for (key, value) in [
            ("hold_ms", "700"),
            ("dark.warning", "#123456"),
            ("light.bar", "#ABCDEF"),
            ("list.stored", "zip .MKV *.foo, bar"),
            ("icon.text", "txt zz"),
        ] {
            assert!(tuning.read(key, value), "{key}");
        }
        tuning.filters = vec![("Mine: not".to_owned(), "a".to_owned())];
        tuning.filters[0].0 = "Mine".to_owned();
        assert_eq!(tuning.numbers.hold_ms, 700);
        assert_eq!(tuning.colors[1].warning, 0x123456);
        assert_eq!(tuning.lists.stored, ["zip", "mkv", "foo", "bar"]);
        assert_eq!(tuning.kinds.get("zz"), Some(&IconKind::Text));
        assert_eq!(tuning.kinds.get("log"), None);

        let mut text = String::new();
        tuning.write(&mut text);
        let mut again = Tuning::default();
        again.filters.clear();
        for line in text.lines().filter(|line| line.contains('=')) {
            let (key, value) = line.split_once('=').unwrap();
            assert!(again.read(key, value), "{line}");
        }
        assert_eq!(again, tuning);
    }

    #[test]
    fn values_that_make_no_sense_change_nothing() {
        let mut tuning = Tuning::default();
        for (key, value) in [
            ("hold_ms", "0"),
            ("hold_ms", "soon"),
            ("tab_width", "-1"),
            ("dark.text", "white"),
            ("dark.text", "#+12345"),
            ("dark.nothing", "#000000"),
            ("icon.nothing", "txt"),
            ("copy_filter", "nameless"),
        ] {
            assert!(tuning.read(key, value), "{key}");
        }
        assert_eq!(tuning, Tuning::default());
        assert!(!tuning.read("theme", "dark"));
        assert!(!tuning.read("left.tab", "name asc C:\\"));
    }
}
