//! Ordering of entries within a panel. Sorting is done in the model, never by
//! the native control.

use std::cmp::Ordering;

use crate::panel::entry::Entry;
use crate::panel::icon_kind::is_runnable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Extension,
    Size,
    Modified,
    /// By folder, in a branch view.
    Folder,
    /// As they were read, folders first.
    Unsorted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self {
            key: SortKey::Name,
            descending: false,
        }
    }
}

impl Sort {
    /// Selecting the current key again reverses the direction; a new key
    /// starts ascending.
    pub fn toggled(self, key: SortKey) -> Self {
        if self.key == key {
            Self {
                key,
                descending: !self.descending,
            }
        } else {
            Self {
                key,
                descending: false,
            }
        }
    }

    /// As [`Sort::compare`], with the files that can be run between the folders
    /// and the other files if `programs_first`. By folder, the folders stay
    /// together.
    pub fn compare_with(&self, programs_first: bool, a: &Entry, b: &Entry) -> Ordering {
        if programs_first && self.key != SortKey::Folder && !a.is_dir() && !b.is_dir() {
            let order = is_runnable(b.sort_ext()).cmp(&is_runnable(a.sort_ext()));
            if order.is_ne() {
                return order;
            }
        }
        self.compare(a, b)
    }

    /// The order of the entries `a` and `b` of a listing.
    pub(crate) fn compare_in(
        &self,
        programs_first: bool,
        entries: &[Entry],
        a: u32,
        b: u32,
    ) -> Ordering {
        let order = self.compare_with(programs_first, &entries[a as usize], &entries[b as usize]);
        order.then_with(|| match self.key == SortKey::Unsorted && self.descending {
            true => b.cmp(&a),
            false => a.cmp(&b),
        })
    }

    /// Total order, but for unsorted: directories first, then the chosen key,
    /// then name, then the raw OS name so that entries differing only in case
    /// are stable.
    /// Directories are always ordered by name, since their size is unknown.
    pub fn compare(&self, a: &Entry, b: &Entry) -> Ordering {
        match (a.is_dir(), b.is_dir()) {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ if self.key == SortKey::Unsorted => return Ordering::Equal,
            _ => {}
        }
        let by_key = if a.is_dir() {
            Ordering::Equal
        } else {
            match self.key {
                SortKey::Name | SortKey::Unsorted => Ordering::Equal,
                SortKey::Extension => a.sort_ext().cmp(b.sort_ext()),
                SortKey::Size => a.size().cmp(&b.size()),
                SortKey::Modified => a.modified().cmp(&b.modified()),
                SortKey::Folder => a.folder_key().cmp(b.folder_key()),
            }
        };
        let ordered = by_key
            .then_with(|| a.sort_key().cmp(b.sort_key()))
            .then_with(|| a.name().cmp(b.name()))
            .then_with(|| a.folder_key().cmp(b.folder_key()));
        if self.descending && !(a.is_dir() && self.key != SortKey::Name) {
            ordered.reverse()
        } else {
            ordered
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::entry::{Attributes, EntryKind};

    fn entry(name: &str, kind: EntryKind, size: u64) -> Entry {
        Entry::new(name.into(), kind, size, None, Attributes::default())
    }

    fn sorted(sort: Sort, mut entries: Vec<Entry>) -> Vec<String> {
        entries.sort_by(|a, b| sort.compare(a, b));
        entries
            .iter()
            .map(|e| e.name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn directories_first_then_case_insensitive_names() {
        let entries = vec![
            entry("b.txt", EntryKind::File, 1),
            entry("Zeta", EntryKind::Directory, 0),
            entry("A.txt", EntryKind::File, 1),
            entry("alpha", EntryKind::Directory, 0),
        ];
        assert_eq!(
            sorted(Sort::default(), entries),
            ["alpha", "Zeta", "A.txt", "b.txt"]
        );
    }

    #[test]
    fn size_descending_keeps_directories_by_name() {
        let sort = Sort {
            key: SortKey::Size,
            descending: true,
        };
        let entries = vec![
            entry("small", EntryKind::File, 1),
            entry("b-dir", EntryKind::Directory, 0),
            entry("big", EntryKind::File, 100),
            entry("a-dir", EntryKind::Directory, 0),
        ];
        assert_eq!(sorted(sort, entries), ["a-dir", "b-dir", "big", "small"]);
    }

    #[test]
    fn toggling_same_key_reverses() {
        let sort = Sort::default().toggled(SortKey::Name);
        assert!(sort.descending);
        assert_eq!(
            sort.toggled(SortKey::Size),
            Sort {
                key: SortKey::Size,
                descending: false
            }
        );
    }

    #[test]
    fn programs_come_right_after_folders_in_both_directions() {
        let entries = [
            entry("a.txt", EntryKind::File, 1),
            entry("z.EXE", EntryKind::File, 2),
            entry("docs", EntryKind::Directory, 0),
            entry("build.ps1", EntryKind::File, 3),
            entry("b.txt", EntryKind::File, 4),
        ];
        let names = |sort: Sort| {
            let mut sorted: Vec<&Entry> = entries.iter().collect();
            sorted.sort_by(|a, b| sort.compare_with(true, a, b));
            let names = sorted.iter().map(|e| e.name().to_string_lossy());
            names.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(names(Sort::default()), "docs build.ps1 z.EXE a.txt b.txt");
        let descending = Sort::default().toggled(SortKey::Name);
        assert_eq!(names(descending), "docs z.EXE build.ps1 b.txt a.txt");
    }
}
