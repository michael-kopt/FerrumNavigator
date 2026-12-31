//! Generic icons: what kind of thing an entry is, from its name alone.
//!
//! Like Total Commander's standard icons, this needs no file system or shell
//! access, so it is instant for any number of rows and any location. The
//! frontend draws one glyph per kind.

use crate::panel::Row;
use crate::panel::entry::Entry;
use crate::tuning;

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
    /// Left behind or half done: backups, partial downloads.
    Temporary,
}

/// Whether a file with this case-folded extension can be run: the program
/// group, and installers. Asked for every comparison of a sort, so it looks
/// at a short list.
pub fn is_runnable(ext: &str) -> bool {
    tuning::get().lists.programs.iter().any(|p| p == ext)
}

impl IconKind {
    pub const ALL: [IconKind; 26] = [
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
        IconKind::Temporary,
    ];

    /// Position in `ALL`, for frontends that keep one image per kind.
    pub fn index(self) -> usize {
        self as usize
    }

    /// The kinds that go by the extension, their names in the settings file and
    /// the extensions that belong to them unless that file says otherwise.
    pub const EXTENSIONS: [(IconKind, &'static str, &'static str); 23] = [
        (
            IconKind::Text,
            "text",
            "txt log md mdx markdown rst adoc org tex nfo diz 1st me srt sub ass vtt",
        ),
        (
            IconKind::Document,
            "document",
            "doc docx docm dot dotx dotm odt ott rtf wpd wps sxw pages",
        ),
        (IconKind::Pdf, "pdf", "pdf xps oxps djvu ps"),
        (
            IconKind::Spreadsheet,
            "spreadsheet",
            "xls xlsx xlsm xlsb xlt xltx xltm ods ots csv tsv numbers",
        ),
        (
            IconKind::Presentation,
            "presentation",
            "ppt pptx pptm pps ppsx pot potx odp otp",
        ),
        (
            IconKind::Image,
            "image",
            "jpg jpeg jpe jfif png apng gif bmp dib tif tiff webp heic heif avif ico cur ani \
             icns svg eps ai emf wmf cdr odg psd psb raw cr2 cr3 nef arw dng raf orf rw2 jp2 \
             jxl tga pcx dds exr hdr xcf kra sketch fig",
        ),
        (
            IconKind::Audio,
            "audio",
            "mp3 wav flac ogg oga opus m4a m4b aac wma aiff aif aifc ape wv mpc ac3 dts amr \
             caf au mid midi alac mod s3m xm m3u m3u8 pls cue",
        ),
        (
            IconKind::Video,
            "video",
            "mp4 m4v mkv avi mov wmv webm flv f4v mpg mpeg m2v m2ts mts 3gp 3g2 ogv ogm asf \
             divx rm rmvb vob",
        ),
        (
            IconKind::Archive,
            "archive",
            "zip zipx 7z rar tar gz tgz bz2 tbz2 xz txz zst tzst br lz lz4 lzma cab arj lzh \
             lha ace sit cpio z",
        ),
        (
            IconKind::Code,
            "code",
            "rs c h cc cpp cxx hpp hxx hh inl ixx cs csx java kt kts go py pyw pyi rb php js \
             mjs cjs jsx ts cts tsx swift m mm scala clj ex exs erl lua pl pm r jl dart zig \
             nim ml mli hs fs fsx vb pas asm s f90 sql html htm xhtml css scss sass less \
             json json5 jsonc jsonl xml xsd xsl xslt dtd xaml yaml yml toml proto graphql \
             prisma vue svelte astro razor cshtml asp aspx jsp ipynb diff patch csproj \
             vbproj fsproj sln slnx vcxproj props targets rc cmake gradle groovy tf hcl \
             bicep nix psm1 psd1 gd glsl hlsl wgsl wat map lock",
        ),
        (
            IconKind::Script,
            "script",
            "bat cmd ps1 sh bash zsh fish nu csh ksh vbs wsf jse ahk au3",
        ),
        (
            IconKind::Executable,
            "executable",
            "exe com scr appref-ms appimage msc",
        ),
        (
            IconKind::Library,
            "library",
            "dll sys ocx drv cpl ax so dylib lib a o obj exp pdb ilk pch mui efi tlb winmd \
             wasm node pyd pyc class rlib rmeta",
        ),
        (
            IconKind::Config,
            "config",
            "ini cfg conf config inf reg env properties theme desktop service plist rdp ovpn \
             vmx editorconfig gitignore gitattributes gitmodules dockerignore npmrc bashrc \
             zshrc profile vimrc wslconfig manifest",
        ),
        (
            IconKind::DiskImage,
            "disk_image",
            "iso img nrg mds ccd vhd vhdx avhdx vmdk vdi qcow2 ova ovf wim esd ffu dmg",
        ),
        (
            IconKind::Package,
            "package",
            "msi msp msix msixbundle appx appxbundle msu nupkg deb rpm apk aab ipa snap \
             flatpak pkg jar war ear whl gem crate vsix xpi crx",
        ),
        (
            IconKind::Database,
            "database",
            "db db3 sqlite sqlite3 duckdb mdb accdb dbf mdf ldf ndf sdf odb 1cd parquet \
             arrow avro gguf safetensors onnx npy npz kdbx",
        ),
        (
            IconKind::Certificate,
            "certificate",
            "pem key crt cer der pfx p12 p7b p8 csr pub ppk jks keystore gpg asc sig minisig \
             md5 sha1 sha256 sha512 sfv",
        ),
        (
            IconKind::Font,
            "font",
            "ttf otf ttc woff woff2 eot fon fnt pfb",
        ),
        (
            IconKind::Ebook,
            "ebook",
            "epub mobi azw azw3 kfx fb2 lit chm hlp cbz cbr cb7 cbt",
        ),
        (
            IconKind::Email,
            "email",
            "eml emlx msg oft mbox pst ost vcf ics",
        ),
        (
            IconKind::Model3d,
            "model3d",
            "stl 3mf step stp iges igs fbx glb gltf usd usdz blend dae ply 3ds 3dm skp scad \
             dwg dxf ifc f3d sldprt sldasm",
        ),
        (
            IconKind::Temporary,
            "temporary",
            "tmp temp bak bk bkp backup old orig rej part partial crdownload download swp \
             swo wbk chk gid dmp $$$ ~",
        ),
    ];

    /// The kind of a case-folded extension (without the dot).
    pub fn for_extension(ext: &str) -> IconKind {
        let kinds = &tuning::get().kinds;
        kinds.get(ext).copied().unwrap_or(IconKind::File)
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
    use crate::panel::entry::{Attributes, EntryKind};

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
        assert_eq!(IconKind::for_entry(&file("index.ts")), IconKind::Code);
        assert_eq!(IconKind::for_entry(&file("id.key")), IconKind::Certificate);
        assert_eq!(
            IconKind::for_entry(&file("film.mkv.part")),
            IconKind::Temporary
        );
        assert_eq!(IconKind::for_entry(&file("Makefile")), IconKind::File);
        assert_eq!(IconKind::for_entry(&file("unknown.xyz")), IconKind::File);
    }

    #[test]
    fn programs_can_run() {
        for ext in ["exe", "ps1", "bat", "lnk", "vbs", "scr", "msc", "sh", "msi"] {
            assert!(is_runnable(ext), "{ext}");
        }
        assert!(!is_runnable("psm1") && !is_runnable("txt"));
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
