//! Directory entries as enumerated from a location.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;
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
    pub archive: bool,
}

impl Attributes {
    /// `rahs`, with a dash for each one that is not set.
    pub fn letters(self) -> String {
        [
            (self.read_only, 'r'),
            (self.archive, 'a'),
            (self.hidden, 'h'),
            (self.system, 's'),
        ]
        .map(|(set, letter)| if set { letter } else { '-' })
        .iter()
        .collect()
    }
}

/// Who may do what with a file on a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rights {
    /// As in Unix, with or without the kind of file.
    pub mode: u32,
    /// The same for what a link leads to: 0 when that is nothing. For all
    /// others it is `mode`.
    pub there: u32,
    pub user: String,
    pub group: String,
}

impl Rights {
    /// `rwxr-xr-x`, with `s` and `t` as `ls` has them.
    pub fn letters(&self) -> String {
        let mut letters = String::new();
        for (shift, special, set) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
            let bits = self.mode >> shift;
            let runs = bits & 1 != 0;
            letters.push(if bits & 4 != 0 { 'r' } else { '-' });
            letters.push(if bits & 2 != 0 { 'w' } else { '-' });
            letters.push(match (self.mode & special != 0, runs) {
                (true, true) => set,
                (true, false) => set.to_ascii_uppercase(),
                (false, true) => 'x',
                (false, false) => '-',
            });
        }
        letters
    }
}

/// The folder of a branch view entry, relative to the view's root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    path: PathBuf,
    /// Case-folded.
    key: String,
}

impl Folder {
    pub fn new(path: PathBuf) -> Self {
        let key = path.to_string_lossy().to_lowercase();
        Self { path, key }
    }
}

/// What [`Entry::key`] is for the item at `path` below `location`: case-folded,
/// but not on a server, where names that differ only in case are two items.
pub fn key_of(location: Option<&Path>, path: &Path) -> String {
    let path = path.to_string_lossy();
    match location.is_some_and(|path| crate::remote::device::abilities(path).like_unix) {
        true => path.into_owned(),
        false => path.to_lowercase(),
    }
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
    /// The size of a folder was added up.
    counted: bool,
    /// It is being added up.
    counting: bool,
    /// Case-folded name used for ordering. Derived once at construction.
    sort_key: Box<str>,
    /// Byte offset of the extension in `sort_key` (after the dot), if any.
    ext_start: Option<usize>,
    /// Set in a branch view for files below its root.
    folder: Option<Arc<Folder>>,
    /// Set for files on a server.
    rights: Option<Box<Rights>>,
    /// `a` and `A` are two items there.
    exact: bool,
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
            counted: false,
            counting: false,
            sort_key,
            ext_start,
            folder: None,
            rights: None,
            exact: false,
        }
    }

    /// For an item of a place that tells `a` from `A`, see [`key_of`].
    pub fn exact(mut self) -> Self {
        self.exact = true;
        self
    }

    pub fn with_rights(mut self, rights: Rights) -> Self {
        self.rights = Some(Box::new(rights));
        self
    }

    pub fn rights(&self) -> Option<&Rights> {
        self.rights.as_deref()
    }

    /// The attributes as panels show them: `-a--`, or on a server
    /// `rw-r--r-- root root`.
    pub fn attributes_text(&self) -> String {
        match &self.rights {
            Some(rights) => format!("{} {} {}", rights.letters(), rights.user, rights.group),
            None => self.attributes.letters(),
        }
    }

    /// The same entry as part of a branch view.
    pub fn in_folder(mut self, folder: Arc<Folder>) -> Self {
        self.folder = Some(folder);
        self
    }

    /// Where the entry is, from the panel's location. Use this, not the
    /// name, to reach the file.
    pub fn path(&self) -> PathBuf {
        match &self.folder {
            Some(folder) => folder.path.join(&self.name),
            None => PathBuf::from(&self.name),
        }
    }

    /// The entry's folder below the panel's location; empty when it is
    /// directly in it.
    pub fn folder(&self) -> Cow<'_, str> {
        self.folder
            .as_ref()
            .map_or(Cow::Borrowed(""), |f| f.path.to_string_lossy())
    }

    /// Case-folded [`Entry::folder`], for sorting.
    pub fn folder_key(&self) -> &str {
        self.folder.as_ref().map_or("", |f| &f.key)
    }

    /// Tells entries of one panel apart, see [`key_of`].
    pub fn key(&self) -> Cow<'_, str> {
        if self.exact {
            return Cow::Owned(self.path().to_string_lossy().into_owned());
        }
        match &self.folder {
            Some(folder) => Cow::Owned(format!("{}{MAIN_SEPARATOR}{}", folder.key, self.sort_key)),
            None => Cow::Borrowed(&self.sort_key),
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

    /// Whether [`Entry::size`] says something: not for a folder whose
    /// contents were not added up.
    pub fn has_size(&self) -> bool {
        self.counted || !self.is_dir()
    }

    pub(crate) fn set_folder_size(&mut self, size: u64) {
        (self.size, self.counted, self.counting) = (size, true, false);
    }

    /// Whether the size of this folder is being added up.
    pub fn is_counting(&self) -> bool {
        self.counting
    }

    pub(crate) fn set_counting(&mut self) {
        self.counting = true;
    }

    pub fn modified(&self) -> Option<SystemTime> {
        self.modified
    }

    pub fn attributes(&self) -> Attributes {
        self.attributes
    }

    /// Case-folded name used for sorting.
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
    fn attributes_are_four_letters_or_dashes() {
        let mut attributes = Attributes::default();
        assert_eq!(attributes.letters(), "----");
        attributes.archive = true;
        assert_eq!(attributes.letters(), "-a--");
        (attributes.read_only, attributes.hidden, attributes.system) = (true, true, true);
        assert_eq!(attributes.letters(), "rahs");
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
