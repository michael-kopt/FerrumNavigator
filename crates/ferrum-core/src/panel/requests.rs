//! What an action does with what a panel shows: whether it can be done there,
//! with which items, and what to ask first. The frontends show the questions
//! and run the work.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::archive;
use crate::jobs::fileops;
use crate::keymap::Action;
use crate::panel::entry::{Entry, Rights};
use crate::panel::loader::Side;
use crate::panel::navigator::{Command, Navigator};
use crate::panel::sort::SortKey;
use crate::panel::{Panel, Row};
use crate::remote::device::{self, Shown as _};
use crate::settings::{PanelSettings, SavedTab};
use crate::text;

/// Said of names from a panel that is still being read, or was not to the end.
pub const INCOMPLETE: &str = "\n\nThis list is incomplete. Only the files listed at this \
                              moment are included.";

/// The command of an action that needs nothing but the panel.
pub fn command(action: Action) -> Option<Command> {
    use Action as A;
    Some(match action {
        A::Open => Command::Open,
        A::GoParent => Command::GoParent,
        A::ToggleMark => Command::ToggleMarkAndAdvance,
        A::MarkAll => Command::MarkAll,
        A::UnmarkAll => Command::UnmarkAll,
        A::Unsorted => Command::SortBy(SortKey::Unsorted),
        A::ReverseSort => Command::ReverseSort,
        A::Refresh => Command::Refresh,
        A::SortByName => Command::SortBy(SortKey::Name),
        A::SortByExtension => Command::SortBy(SortKey::Extension),
        A::SortByModified => Command::SortBy(SortKey::Modified),
        A::SortBySize => Command::SortBy(SortKey::Size),
        A::HistoryBack => Command::HistoryBack(1),
        A::HistoryForward => Command::HistoryForward(1),
        A::InvertMarks => Command::InvertMarks {
            include_folders: false,
        },
        A::InvertMarksAll => Command::InvertMarks {
            include_folders: true,
        },
        A::NewTab => Command::NewTab,
        A::NextTab => Command::NextTab,
        A::PreviousTab => Command::PreviousTab,
        _ => return None,
    })
}

/// Who deletes the items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deleter {
    /// The system, which has a Recycle Bin.
    System,
    /// Nobody but the system's file manager: the question is whether to show
    /// them there.
    FileManager,
    /// What talks to the device or server.
    Device,
    /// The files are in this archive.
    Archive(PathBuf),
}

/// What is to be deleted, once the user has said yes to the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletion {
    pub folder: PathBuf,
    pub names: Vec<OsString>,
    pub by: Deleter,
    pub question: String,
}

/// The item under the cursor, for the quick view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnderCursor {
    Nothing,
    Folder {
        path: PathBuf,
        modified: Option<SystemTime>,
        /// No program can open it where it is.
        needs_reading: bool,
    },
    File {
        path: PathBuf,
        size: u64,
        modified: Option<SystemTime>,
        needs_reading: bool,
    },
}

/// The chosen items for a window with their properties.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub folder: PathBuf,
    pub names: Vec<OsString>,
    /// Of those that have some.
    pub rights: Vec<Rights>,
    /// Whether there are folders. A link to one is not gone into.
    pub folders: bool,
    pub size: String,
    /// Of a single one.
    pub modified: Option<SystemTime>,
}

/// How a list of names gives an item: folders end in a slash.
fn listed(entry: &Entry, path: &Path) -> String {
    let end = match entry.is_dir() {
        true if device::abilities(path).like_unix => "/",
        true => "\\",
        false => "",
    };
    format!("{}{end}", path.shown())
}

impl Panel {
    /// Why an action cannot be done in what the panel shows, if it cannot.
    pub fn refusal(&self, action: Action) -> Option<String> {
        use Action as A;
        let here = self.location().unwrap_or(Path::new(""));
        let can = device::abilities(here);
        if action == A::Permissions {
            let known = self.location().is_some() && (can.permissions || !device::is_on(here));
            return (!known || self.in_archive()).then(|| {
                "Properties are shown for files on this computer, on servers with SSH and in \
                 containers."
                    .to_owned()
            });
        }
        let why = match action {
            _ if self.on_device() => match action {
                A::EditExternally if !can.edits_outside => {
                    "The editor of this program (F4) opens files on a device."
                }
                A::MultiRename if !can.renames_many => {
                    "Files on a device can only be renamed one at a time."
                }
                A::Pack | A::Unpack if !can.archives => {
                    "Archives on a device cannot be made or opened. Copy the files to a folder on \
                     this computer first."
                }
                A::FindFiles if !can.searches => {
                    "Searching on a device is not supported. The branch view lists the files of \
                     all folders below this one, and the quick filter finds names in it."
                }
                _ => return None,
            },
            _ if !self.in_archive() => return None,
            A::EditExternally => {
                "The editor of this program (F4) opens files in ZIP and RAR archives."
            }
            A::Move | A::Rename | A::MultiRename | A::NewFolder | A::NewFile | A::Pack => {
                "Files in an archive can only be copied to a folder (F5) or deleted (F8)."
            }
            A::ContextMenu => "Explorer's menu does not work inside an archive.",
            A::FindFiles => "Searching inside archives is not supported.",
            _ => return None,
        };
        let why = match can.far {
            true => why.replace("on a device", "on a server"),
            false => why.to_owned(),
        };
        Some(format!(
            "{} is not available here.\n\n{why}",
            action.label()
        ))
    }

    /// What F8 deletes, or Shift+F8 if it is `permanent`. `None` when there is
    /// nothing.
    pub fn deletion(&self, permanent: bool) -> Option<Deletion> {
        let folder = self.location()?.to_path_buf();
        let names = self.target_names();
        if names.is_empty() {
            return None;
        }
        let mut what = fileops::describe(&names);
        if self.incomplete() {
            what.push_str(INCOMPLETE);
        }
        let (by, question) = if let Some((archive, _)) = archive::locate(&folder) {
            let name = archive.file_name().unwrap_or_default().to_string_lossy();
            let question =
                format!("Delete from the archive {name}? This cannot be undone.\n\n{what}");
            (Deleter::Archive(archive), question)
        } else if device::is_on(&folder) {
            let place = match device::abilities(&folder).far {
                true => {
                    let name = device::name_of(&folder).unwrap_or_default();
                    let who = match device::is_as_root(&folder) {
                        true => " as root",
                        false => "",
                    };
                    format!("{} {name}{who}", device::word(&folder))
                }
                false => device::word(&folder).to_owned(),
            };
            let question = format!("Delete from the {place}? This cannot be undone.\n\n{what}");
            (Deleter::Device, question)
        } else if device::is_kept(&folder) {
            let question = "Windows lets only Explorer delete files on a linked phone.\n\n\
                            Show the files in Explorer, selected, to delete them there?";
            (Deleter::FileManager, question.to_owned())
        } else {
            let question = match permanent {
                true => format!("Delete permanently? This cannot be undone.\n\n{what}"),
                false => format!("Move to the Recycle Bin?\n\n{what}"),
            };
            (Deleter::System, question)
        };
        Some(Deletion {
            folder,
            names,
            by,
            question,
        })
    }

    /// What a quick view beside the panel shows.
    pub fn under_cursor(&self) -> UnderCursor {
        let Some(Row::Entry { entry, .. }) = self.row(self.cursor()) else {
            return UnderCursor::Nothing;
        };
        let (modified, needs_reading) = (entry.modified(), self.needs_reading());
        if entry.is_dir() {
            let folder = self.location().unwrap_or(Path::new(""));
            return UnderCursor::Folder {
                path: folder.join(entry.path()),
                modified,
                needs_reading,
            };
        }
        match self.cursor_file() {
            Some(path) => UnderCursor::File {
                path,
                size: entry.size(),
                modified,
                needs_reading,
            },
            None => UnderCursor::Nothing,
        }
    }

    /// The marked items, or the one under the cursor, as text: one line for
    /// each. `date` says when an item was changed, for lines with details.
    pub fn names_as_text(
        &self,
        with_path: bool,
        details: Option<&dyn Fn(SystemTime) -> String>,
    ) -> Vec<String> {
        let root = self.location().unwrap_or(Path::new(""));
        let entries = self.targets().into_iter();
        entries
            .map(|entry| {
                let line = match with_path {
                    true => listed(entry, &root.join(entry.path())),
                    false => listed(entry, Path::new(entry.name())),
                };
                let Some(date) = details else {
                    return line;
                };
                let size = match entry.has_size() {
                    true => entry.size().to_string(),
                    false => String::new(),
                };
                let date = entry.modified().map(date).unwrap_or_default();
                format!("{line}\t{size}\t{date}\t{}", entry.attributes_text())
            })
            .collect()
    }

    /// The marked items for a file that can be loaded again.
    pub fn marks_as_text(&self) -> String {
        let entries = self.targets().into_iter();
        entries
            .map(|entry| format!("{}\r\n", listed(entry, &entry.path())))
            .collect()
    }

    /// What is known of the chosen items; `None` when there are none.
    pub fn summary(&self, separator: &str) -> Option<Summary> {
        let entries = self.target_entries();
        let folder = self.location()?.to_path_buf();
        let names = self.target_names();
        if names.is_empty() {
            return None;
        }
        let files = entries.iter().filter(|entry| !entry.is_dir());
        let bytes: u64 = files.clone().map(|entry| entry.size()).sum();
        let exact = text::group_digits(bytes, separator);
        let size = match (files.count(), entries.len()) {
            (0, 1) => "Folder".to_owned(),
            (_, 1) => format!("{} ({exact} bytes)", text::human_bytes(bytes)),
            (files, all) => format!(
                "{} in {files} of {all} items, without what is in folders",
                text::human_bytes(bytes)
            ),
        };
        let is_folder = |entry: &&Entry| entry.is_dir() && !entry.attributes().reparse_point;
        Some(Summary {
            folder,
            names,
            rights: entries.iter().filter_map(|e| e.rights().cloned()).collect(),
            folders: entries.iter().any(is_folder),
            size,
            modified: match &entries[..] {
                [entry] => entry.modified(),
                _ => None,
            },
        })
    }

    /// Where files go that are dropped on `row`: into the folder there, or into
    /// that of the panel. `None` when nothing can be put there.
    pub fn drop_folder(&self, row: Option<usize>) -> Option<PathBuf> {
        let folder = self.location()?;
        if self.in_archive() {
            let (archive, _) = archive::locate(folder)?;
            archive
                .file_name()
                .filter(|name| archive::can_change(name))?;
        }
        match row.and_then(|row| self.row(row)) {
            Some(Row::Entry { entry, .. }) if entry.is_dir() => Some(folder.join(entry.path())),
            Some(Row::Parent) if self.branch().is_none() => folder.parent().map(Path::to_path_buf),
            _ => Some(folder.to_path_buf()),
        }
    }
}

impl Navigator {
    /// The other panel's folder, if files from `side` can go there with F5 and
    /// F6.
    pub fn transfer_target(&self, side: Side) -> Option<PathBuf> {
        let packs = !self.panel(side).in_archive();
        let other = self.panel(side.other());
        let place = other.location()?;
        let fits = match archive::locate(place) {
            Some((archive, _)) => packs && archive.file_name().is_some_and(archive::can_change),
            // Nothing goes straight from an archive to a device.
            None => !other.in_archive() && (packs || !other.on_device()),
        };
        fits.then(|| place.to_path_buf())
    }

    /// The same for what comes out of archives that are packed or unpacked:
    /// only a folder on this computer.
    pub fn unpack_target(&self, side: Side) -> Option<PathBuf> {
        let other = self.panel(side.other());
        let place = other.location().filter(|_| !other.needs_reading());
        place.map(Path::to_path_buf)
    }

    /// A panel's tabs, for a file. Column widths are not part of them.
    pub fn tabs_to_save(&self, side: Side) -> PanelSettings {
        let (states, active) = self.tab_states(side);
        let mut panel = PanelSettings::default();
        for (index, state) in states.into_iter().enumerate() {
            let Some(location) = state.location else {
                continue;
            };
            if index == active {
                panel.active_tab = panel.tabs.len();
            }
            panel.tabs.push(SavedTab {
                location,
                sort: state.sort,
                tag: self.tab_tag(side, index),
            });
        }
        panel
    }
}

/// Typed characters further apart than this start a new prefix.
const TYPED_APART: Duration = Duration::from_millis(1000);

/// Characters typed in a list, which go to the next name that begins so.
#[derive(Debug, Default)]
pub struct TypeAhead {
    text: String,
    at: Option<Instant>,
}

impl TypeAhead {
    /// Takes a character. Gives the prefix to look for, and whether to look
    /// after the cursor: one letter again and again goes through its names.
    pub fn typed(&mut self, ch: char, now: Instant) -> (String, bool) {
        let apart = |at: Instant| now.saturating_duration_since(at) > TYPED_APART;
        if self.at.is_none_or(apart) {
            self.text.clear();
        }
        self.text.extend(ch.to_lowercase());
        self.at = Some(now);
        let mut chars = self.text.chars();
        let first = chars.next().unwrap_or(ch);
        let more = self.text.chars().count() > 1;
        match more && chars.all(|c| c == first) {
            true => (first.to_string(), true),
            false => (self.text.clone(), false),
        }
    }

    /// The next character begins anew.
    pub fn forget(&mut self) {
        self.at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::entry::{Attributes, EntryKind};
    use crate::remote::device::Kind;

    fn showing(folder: PathBuf, entries: Vec<Entry>) -> Panel {
        let mut panel = Panel::new();
        let (request, _) = panel.begin_load(folder, None, false);
        if !entries.is_empty() {
            panel.apply_batch(request, entries).unwrap();
        }
        panel.finish_load(request, None, None).unwrap();
        panel.cursor_down(1);
        panel
    }

    fn file(name: &str, size: u64) -> Entry {
        let none = Attributes::default();
        Entry::new(name.into(), EntryKind::File, size, None, none)
    }

    fn folder(name: &str) -> Entry {
        let none = Attributes::default();
        Entry::new(name.into(), EntryKind::Directory, 0, None, none)
    }

    fn server() -> PathBuf {
        device::root_at(Kind::Ssh, "web").join("etc")
    }

    #[test]
    fn what_cannot_be_done_is_said() {
        let why = |at: PathBuf, action| showing(at, vec![]).refusal(action);
        let phone = || device::root("Pixel").join("Storage");
        for action in [Action::Pack, Action::MultiRename, Action::Permissions] {
            assert_eq!(why("/data".into(), action), None);
        }
        let said = why(phone(), Action::MultiRename).unwrap();
        assert!(said.contains("Files on a device can only"), "{said}");
        assert_eq!(why(server(), Action::MultiRename), None);
        let said = why(server(), Action::Pack).unwrap();
        assert!(said.contains("Archives on a server cannot"), "{said}");
        assert!(why(phone(), Action::Permissions).is_some());
        assert_eq!(why(server(), Action::Permissions), None);
        let web = device::root_at(Kind::WebDav, "nas");
        assert!(why(web, Action::Permissions).is_some());
    }

    #[test]
    fn deleting_says_what_and_from_where() {
        let of = |at: PathBuf, permanent| {
            let panel = showing(at, vec![file("a", 1)]);
            panel.deletion(permanent).unwrap()
        };
        let here = of("/data".into(), false);
        assert_eq!(here.by, Deleter::System);
        assert!(here.question.starts_with("Move to the Recycle Bin?"));
        let here = of("/data".into(), true);
        assert!(here.question.starts_with("Delete permanently?"));
        let there = of(server(), false);
        assert_eq!(there.by, Deleter::Device);
        let start = "Delete from the server web? This cannot be undone.";
        assert!(there.question.starts_with(start), "{}", there.question);
        let there = of(device::as_root(&server(), true), false);
        assert!(there.question.contains("server web as root?"));
        let there = of(device::root("Pixel").join("Storage"), false);
        assert!(there.question.starts_with("Delete from the device?"));
        assert_eq!(showing("/data".into(), vec![]).deletion(false), None);
    }

    #[test]
    fn names_and_sizes_are_written() {
        let mut panel = showing("/data".into(), vec![folder("sub"), file("a", 1234)]);
        assert_eq!(panel.names_as_text(false, None), ["sub\\"]);
        assert_eq!(panel.summary(",").unwrap().size, "Folder");
        assert!(matches!(panel.under_cursor(), UnderCursor::Folder { .. }));
        panel.mark_all();
        assert_eq!(panel.marks_as_text(), "sub\\\r\na\r\n");
        let date = &|_| "now".to_owned() as String;
        let lines = panel.names_as_text(false, Some(date));
        assert!(lines[1].starts_with("a\t1234\t\t"), "{lines:?}");
        let summary = panel.summary(",").unwrap();
        assert!(summary.folders && summary.names.len() == 2);
        assert!(summary.size.contains(" in 1 of 2 items"));
        let there = showing(server(), vec![folder("sub")]);
        assert_eq!(there.names_as_text(true, None), ["ssh://web/etc/sub/"]);
    }

    #[test]
    fn typed_letters_make_a_prefix() {
        let mut typed = TypeAhead::default();
        let start = Instant::now();
        let mut at = |ch, ms| typed.typed(ch, start + Duration::from_millis(ms));
        assert_eq!(at('A', 0), ("a".to_owned(), false));
        assert_eq!(at('b', 900), ("ab".to_owned(), false));
        assert_eq!(at('c', 2000), ("c".to_owned(), false));
        assert_eq!(at('c', 2100), ("c".to_owned(), true));
        typed.forget();
        let again = typed.typed('c', start + Duration::from_millis(2200));
        assert_eq!(again, ("c".to_owned(), false));
    }
}
