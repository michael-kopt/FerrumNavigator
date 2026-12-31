//! What F3 and the quick view show: a file, or one in an archive, in a window
//! of [`crate::view::editor`] that changes nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_core::archive::zip::Content;
use ferrum_core::edit::Editor;
use ferrum_core::edit::bytes::{Disk, Memory, Shared, Source};
use ferrum_core::picture::{HEAD, Kind};
use ferrum_core::remote::device::Shown;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontIndirectW, FF_MODERN, FIXED_PITCH, GetDC, GetTextMetricsW, HFONT,
    HGDIOBJ, LOGFONTW, ReleaseDC, SelectObject, TEXTMETRICW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;

pub use crate::view::editor::{WM_APP_QUICK_KEY, create_quick, show};

/// What a viewer shows.
#[derive(Debug, Clone)]
pub enum Subject {
    File(PathBuf),
    /// A file in an archive, and what to call it.
    Member(PathBuf, Arc<Content>),
    /// A file that was read from a device, and where it is there.
    Read(PathBuf, Vec<u8>),
}

/// A subject opened and read as far as it is seen first, which may take a
/// while and is done on a thread.
pub struct Opened {
    /// Empty for words in place of a file.
    pub path: PathBuf,
    /// It can be read again.
    pub on_disk: bool,
    pub editor: Editor,
    /// What it is, if it is a picture, and its bytes.
    pub picture: Option<(Kind, Arc<dyn Source>)>,
}

impl Opened {
    pub fn new(subject: Subject) -> std::io::Result<Self> {
        let (path, source, on_disk): (_, Arc<dyn Source>, _) = match subject {
            Subject::File(path) => {
                let disk = Disk::view(&path)?;
                (path, Arc::new(disk), true)
            }
            Subject::Member(path, content) => (path, Arc::new(Shared::new(content.open()?)), false),
            Subject::Read(path, bytes) => (path, Arc::new(Memory(bytes)), false),
        };
        let mut head = [0; HEAD];
        let read = source.read_at(0, &mut head)?;
        let picture = Kind::of(&head[..read], &path).map(|kind| (kind, source.clone()));
        let mut editor = Editor::new(source, None)?;
        editor.set_wrap(true);
        editor.rows(100);
        Ok(Self {
            path,
            on_disk,
            editor,
            picture,
        })
    }

    /// Words in place of a file, for the quick view.
    pub fn note(text: &str) -> Self {
        let mut editor =
            Editor::new(Arc::new(Memory(text.into())), None).expect("memory can always be read");
        editor.set_wrap(true);
        Self {
            path: PathBuf::new(),
            on_disk: false,
            editor,
            picture: None,
        }
    }
}

/// Opens a viewer for `subject` over the area of `near`; from a picture it goes
/// on to the `others`, in this order. Fails with a readable message when the
/// file cannot be opened.
pub fn open(subject: Subject, others: Vec<PathBuf>, near: HWND) -> Result<(), String> {
    let path = match &subject {
        Subject::File(path) | Subject::Member(path, _) | Subject::Read(path, _) => path.clone(),
    };
    let failed = |error: String| cannot_view(&path, &error);
    let opened = Opened::new(subject).map_err(|error| failed(error.to_string()))?;
    crate::view::editor::open_viewer(opened, others, near).map_err(failed)
}

fn cannot_view(path: &Path, error: &str) -> String {
    format!("Cannot view {}:\n{error}", path.shown())
}

/// The font of file contents for the DPI of a window, which the caller
/// deletes, and the width and height of its characters.
pub fn fixed_font(hwnd: HWND) -> (HFONT, i32, i32) {
    // SAFETY: plain GDI calls on a live window; its DC is given back.
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let mut logfont = LOGFONTW {
            lfHeight: -(10 * dpi / 72),
            lfQuality: CLEARTYPE_QUALITY,
            lfPitchAndFamily: FIXED_PITCH.0 | FF_MODERN.0,
            ..Default::default()
        };
        for (i, c) in "Consolas".encode_utf16().enumerate() {
            logfont.lfFaceName[i] = c;
        }
        let font = CreateFontIndirectW(&logfont);
        let dc = GetDC(Some(hwnd));
        let previous = SelectObject(dc, HGDIOBJ(font.0));
        let mut metrics = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &mut metrics);
        SelectObject(dc, previous);
        ReleaseDC(Some(hwnd), dc);
        let height = metrics.tmHeight + metrics.tmExternalLeading;
        (font, metrics.tmAveCharWidth.max(1), height.max(1))
    }
}
