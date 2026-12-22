//! Directory entries as enumerated from a location.

use std::ffi::{OsStr, OsString};
use std::time::SystemTime;

/// What an entry is. Reparse points that act as directories (junctions,
/// directory symlinks) are `Directory` with [`Attributes::reparse_point`] set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
}

/// File attributes that affect display and navigation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attributes {
    pub hidden: bool,
    pub system: bool,
    pub read_only: bool,
    pub reparse_point: bool,
}

/// One item in a directory snapshot.
///
/// The name is kept as the original OS string. Display strings are derived
/// from it and are never used to identify the entry for an operation.
#[derive(Debug, Clone)]
pub struct Entry {
    name: OsString,
    kind: EntryKind,
    size: u64,
    modified: Option<SystemTime>,
    attributes: Attributes,
    /// Case-folded name used for ordering. Derived once at construction.
    sort_key: Box<str>,
    /// Byte offset of the extension in `sort_key` (after the dot), if any.
    ext_start: Option<usize>,
}

impl Entry {
    pub fn new(
        name: OsString,
        kind: EntryKind,
        size: u64,
        modified: Option<SystemTime>,
        attributes: Attributes,
    ) -> Self {
        let sort_key: Box<str> = name.to_string_lossy().to_lowercase().into_boxed_str();
        let ext_start = match kind {
            EntryKind::Directory => None,
            // A leading dot (".gitignore") is part of the name, not an extension.
            EntryKind::File => sort_key
                .rfind('.')
                .filter(|&dot| dot > 0 && dot + 1 < sort_key.len())
                .map(|dot| dot + 1),
        };
        Self {
            name,
            kind,
            size,
            modified,
            attributes,
            sort_key,
            ext_start,
        }
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Directory
    }

    /// Size in bytes. Zero for directories until their size is calculated.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }

    pub fn attributes(&self) -> Attributes {
        self.attributes
    }

    /// Case-folded name used for sorting and identity comparisons in views.
    pub fn sort_key(&self) -> &str {
        &self.sort_key
    }

    /// Case-folded extension without the dot; empty for directories.
    pub fn sort_ext(&self) -> &str {
        self.ext_start.map_or("", |start| &self.sort_key[start..])
    }

    /// Display name split into (stem, extension) for the name and extension
    /// columns. Directories show their full name and no extension.
    pub fn display_parts(&self) -> (String, String) {
        let full = self.name.to_string_lossy();
        if self.kind == EntryKind::Directory {
            return (full.into_owned(), String::new());
        }
        match full.rfind('.') {
            Some(dot) if dot > 0 && dot + 1 < full.len() => {
                (full[..dot].to_owned(), full[dot + 1..].to_owned())
            }
            _ => (full.into_owned(), String::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> Entry {
        Entry::new(name.into(), EntryKind::File, 0, None, Attributes::default())
    }

    #[test]
    fn splits_extension() {
        assert_eq!(
            file("Report.Final.PDF").display_parts(),
            ("Report.Final".into(), "PDF".into())
        );
        assert_eq!(file("Report.Final.PDF").sort_ext(), "pdf");
    }

    #[test]
    fn leading_and_trailing_dots_are_not_extensions() {
        assert_eq!(file(".gitignore").sort_ext(), "");
        assert_eq!(file(".gitignore").display_parts().0, ".gitignore");
        assert_eq!(file("name.").sort_ext(), "");
    }

    #[test]
    fn directories_have_no_extension() {
        let dir = Entry::new(
            "photos.2024".into(),
            EntryKind::Directory,
            0,
            None,
            Attributes::default(),
        );
        assert_eq!(dir.sort_ext(), "");
        assert_eq!(dir.display_parts(), ("photos.2024".into(), String::new()));
    }
}
