//! Generic icons: what kind of thing an entry is, from its name alone.
//!
//! Like Total Commander's standard icons, this needs no file system or shell
//! access, so it is instant for any number of rows and any location. The
//! frontend draws one glyph per kind.

use crate::entry::Entry;
use crate::panel::Row;

/// The generic icon of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconKind {
    Parent,
    Folder,
    File,
    Text,
    Document,
    Pdf,
    Spreadsheet,
    Presentation,
    Image,
    Audio,
    Video,
    Archive,
    Code,
    Script,
    Executable,
    Library,
    Config,
    DiskImage,
    Package,
    Database,
    Certificate,
    Font,
    Ebook,
    Email,
    Model3d,
}

impl IconKind {
    pub const ALL: [IconKind; 25] = [
        IconKind::Parent,
        IconKind::Folder,
        IconKind::File,
        IconKind::Text,
        IconKind::Document,
        IconKind::Pdf,
        IconKind::Spreadsheet,
        IconKind::Presentation,
        IconKind::Image,
        IconKind::Audio,
        IconKind::Video,
        IconKind::Archive,
        IconKind::Code,
        IconKind::Script,
        IconKind::Executable,
        IconKind::Library,
        IconKind::Config,
        IconKind::DiskImage,
        IconKind::Package,
        IconKind::Database,
        IconKind::Certificate,
        IconKind::Font,
        IconKind::Ebook,
        IconKind::Email,
        IconKind::Model3d,
    ];

    /// Position in `ALL`, for frontends that keep one image per kind.
    pub fn index(self) -> usize {
        self as usize
    }

    /// The kind of a case-folded extension (without the dot).
    pub fn for_extension(ext: &str) -> IconKind {
        match ext {
            "txt" | "log" | "md" | "markdown" | "rst" | "nfo" | "diz" | "1st" => IconKind::Text,
            "doc" | "docx" | "docm" | "dot" | "dotx" | "odt" | "rtf" | "wpd" | "pages" => {
                IconKind::Document
            }
            "pdf" | "xps" | "oxps" | "djvu" => IconKind::Pdf,
            "xls" | "xlsx" | "xlsm" | "xlsb" | "ods" | "csv" | "tsv" | "numbers" => {
                IconKind::Spreadsheet
            }
            "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "odp" | "key" => IconKind::Presentation,
            "jpg" | "jpeg" | "jfif" | "png" | "gif" | "bmp" | "dib" | "tif" | "tiff" | "webp"
            | "heic" | "heif" | "avif" | "ico" | "cur" | "svg" | "psd" | "raw" | "cr2" | "nef"
            | "arw" | "dng" | "jxl" | "tga" | "xcf" => IconKind::Image,
            "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "m4a" | "aac" | "wma" | "aiff"
            | "aif" | "ape" | "mid" | "midi" | "alac" => IconKind::Audio,
            "mp4" | "m4v" | "mkv" | "avi" | "mov" | "wmv" | "webm" | "flv" | "mpg" | "mpeg"
            | "ts" | "m2ts" | "3gp" | "vob" => IconKind::Video,
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst"
            | "lz" | "lzma" | "cab" | "arj" | "lzh" | "z" => IconKind::Archive,
            "rs" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "cs" | "java" | "kt"
            | "kts" | "go" | "py" | "pyw" | "rb" | "php" | "js" | "mjs" | "cjs" | "jsx" | "tsx"
            | "swift" | "m" | "mm" | "scala" | "lua" | "pl" | "pm" | "r" | "dart" | "zig"
            | "hs" | "fs" | "fsx" | "vb" | "pas" | "asm" | "s" | "sql" | "html" | "htm"
            | "xhtml" | "css" | "scss" | "less" | "json" | "jsonc" | "xml" | "xaml" | "yaml"
            | "yml" | "toml" | "proto" | "graphql" | "vue" | "svelte" | "ipynb" | "diff"
            | "patch" | "csproj" | "sln" | "vcxproj" | "props" | "targets" | "cmake" | "gradle"
            | "lock" => IconKind::Code,
            "bat" | "cmd" | "ps1" | "psm1" | "psd1" | "sh" | "bash" | "zsh" | "fish" | "vbs"
            | "wsf" | "ahk" => IconKind::Script,
            "exe" | "com" | "scr" | "appref-ms" => IconKind::Executable,
            "dll" | "sys" | "ocx" | "drv" | "cpl" | "so" | "dylib" | "lib" | "a" | "o" | "obj"
            | "pdb" | "mui" | "efi" => IconKind::Library,
            "ini" | "cfg" | "conf" | "config" | "inf" | "reg" | "env" | "properties"
            | "editorconfig" | "gitignore" | "gitattributes" | "manifest" => IconKind::Config,
            "iso" | "img" | "vhd" | "vhdx" | "vmdk" | "wim" | "esd" | "dmg" => IconKind::DiskImage,
            "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "msu" | "nupkg" | "deb"
            | "rpm" | "apk" | "jar" | "whl" | "crate" | "vsix" => IconKind::Package,
            "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "dbf" | "mdf" | "ldf" | "kdbx" => {
                IconKind::Database
            }
            "pem" | "crt" | "cer" | "der" | "pfx" | "p12" | "p7b" | "csr" | "pub" | "ppk"
            | "gpg" | "asc" | "sig" => IconKind::Certificate,
            "ttf" | "otf" | "ttc" | "woff" | "woff2" | "fon" | "fnt" => IconKind::Font,
            "epub" | "mobi" | "azw" | "azw3" | "fb2" | "chm" | "cbz" | "cbr" => IconKind::Ebook,
            "eml" | "msg" | "mbox" | "pst" | "ost" | "vcf" | "ics" => IconKind::Email,
            "stl" | "3mf" | "step" | "stp" | "iges" | "igs" | "fbx" | "glb" | "gltf" | "blend"
            | "dae" | "ply" | "3ds" => IconKind::Model3d,
            _ => IconKind::File,
        }
    }

    pub fn for_entry(entry: &Entry) -> IconKind {
        if entry.is_dir() {
            IconKind::Folder
        } else {
            IconKind::for_extension(entry.sort_ext())
        }
    }

    pub fn for_row(row: Row<'_>) -> IconKind {
        match row {
            Row::Parent => IconKind::Parent,
            Row::Entry { entry, .. } => IconKind::for_entry(entry),
        }
    }
}

/// Whether a row gets a link overlay: shortcuts, symbolic links and
/// junctions.
pub fn is_link(row: Row<'_>) -> bool {
    match row {
        Row::Parent => false,
        Row::Entry { entry, .. } => {
            entry.attributes().reparse_point
                || matches!(entry.sort_ext(), "lnk" | "url" | "website" | "pif")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{Attributes, EntryKind};

    fn file(name: &str) -> Entry {
        Entry::new(name.into(), EntryKind::File, 0, None, Attributes::default())
    }

    #[test]
    fn all_lists_every_kind_at_its_index() {
        for (position, kind) in IconKind::ALL.iter().enumerate() {
            assert_eq!(kind.index(), position, "{kind:?}");
        }
    }

    #[test]
    fn kinds_follow_the_extension_case_insensitively() {
        assert_eq!(IconKind::for_entry(&file("Report.PDF")), IconKind::Pdf);
        assert_eq!(IconKind::for_entry(&file("photo.jpeg")), IconKind::Image);
        assert_eq!(
            IconKind::for_entry(&file("backup.tar.gz")),
            IconKind::Archive
        );
        assert_eq!(IconKind::for_entry(&file("main.rs")), IconKind::Code);
        assert_eq!(
            IconKind::for_entry(&file("setup.exe")),
            IconKind::Executable
        );
        assert_eq!(IconKind::for_entry(&file("build.ps1")), IconKind::Script);
        assert_eq!(IconKind::for_entry(&file("Makefile")), IconKind::File);
        assert_eq!(IconKind::for_entry(&file("unknown.xyz")), IconKind::File);
    }

    #[test]
    fn folders_never_take_a_kind_from_a_dot_in_their_name() {
        let folder = Entry::new(
            "release.zip".into(),
            EntryKind::Directory,
            0,
            None,
            Attributes::default(),
        );
        assert_eq!(IconKind::for_entry(&folder), IconKind::Folder);
        assert_eq!(IconKind::for_row(Row::Parent), IconKind::Parent);
    }

    #[test]
    fn shortcuts_and_reparse_points_are_links() {
        let row = |entry: &Entry| {
            is_link(Row::Entry {
                entry,
                marked: false,
            })
        };
        assert!(row(&file("App.lnk")));
        assert!(!row(&file("App.exe")));
        let junction = Entry::new(
            "Docs".into(),
            EntryKind::Directory,
            0,
            None,
            Attributes {
                reparse_point: true,
                ..Attributes::default()
            },
        );
        assert!(row(&junction));
    }
}
