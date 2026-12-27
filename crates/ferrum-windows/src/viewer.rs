//! The F3 viewer: a top-level window that shows one file through
//! `ferrum_core::viewer`, which reads only what is visible. Each viewer runs
//! on the UI thread; a search runs on its own thread with its own handle and
//! posts the result back.
//!
//! The quick view is the same window as a child of the main window, which
//! gives it one file after the other.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use ferrum_core::text;
use ferrum_core::viewer::{FileSource, MAX_ROW, Mode, Needle, Source, Viewer, find};
use ferrum_core::zip::Content;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontIndirectW, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FF_MODERN,
    FIXED_PITCH, FillRect, GetDC, GetTextExtentPoint32W, GetTextMetricsW, HDC, HFONT, HGDIOBJ,
    InvalidateRect, LOGFONTW, OPAQUE, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT, TextOutW,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SETSEL, SetScrollInfo, ShowScrollBar, WC_EDITW, WC_STATICW};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_END, VK_ESCAPE, VK_F3, VK_F7, VK_HOME,
    VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL,
    GWLP_USERDATA, GetClientRect, GetParent, GetScrollInfo, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW, LoadCursorW,
    MB_ICONWARNING, MoveWindow, PostMessageW, RegisterClassExW, SB_HORZ, SB_VERT, SCROLLINFO,
    SIF_DISABLENOSCROLL, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS, SW_HIDE, SW_SHOW,
    SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPLACEMENT,
    WM_APP, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_DPICHANGED_AFTERPARENT, WM_ERASEBKGND, WM_HSCROLL,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_SETFOCUS,
    WM_SETFONT, WM_SIZE, WM_SYSKEYDOWN, WM_VSCROLL, WNDCLASSEXW, WS_BORDER, WS_CHILD,
    WS_CLIPCHILDREN, WS_HSCROLL, WS_OVERLAPPEDWINDOW, WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

const CLASS: PCWSTR = w!("FerrumViewer");
const STATUS_CLASS: PCWSTR = w!("msctls_statusbar32");
const SB_SETPARTS: u32 = 0x0404;
const SB_SETTEXTW: u32 = 0x040B;
const SBARS_SIZEGRIP: u32 = 0x0100;
/// The search thread's result: wParam is the search id, lParam a boxed
/// `std::result::Result<Option<u64>, String>`.
const WM_APP_FOUND: u32 = WM_APP + 20;
const WM_APP_FIND_ACCEPT: u32 = WM_APP + 21;
const WM_APP_FIND_CANCEL: u32 = WM_APP + 22;
/// Scroll bar range; positions map to fractions of the file.
const SCROLL_MAX: i32 = 10_000;
const MARGIN: i32 = 4;
/// A key the quick view has no use for, in wParam. Sent with lParam 0, the
/// main window answers whether it means something there; posted with 1, it
/// does it.
pub const WM_APP_QUICK_KEY: u32 = WM_APP + 23;
const QUICK_ID: usize = 190;

type AnySource = Box<dyn Source + Send>;

/// What a viewer shows. Kept to open it once more for searching.
#[derive(Debug, Clone)]
pub enum Subject {
    File(PathBuf),
    /// A file in an archive, and what to call it.
    Member(PathBuf, Arc<Content>),
    /// Words in place of a file, for the quick view.
    Note(Arc<str>),
}

struct NoteSource(Arc<str>);

impl Source for NoteSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let rest = self.0.as_bytes().get(offset as usize..).unwrap_or_default();
        let count = rest.len().min(buf.len());
        buf[..count].copy_from_slice(&rest[..count]);
        Ok(count)
    }
}

impl Subject {
    fn path(&self) -> &Path {
        match self {
            Subject::File(path) | Subject::Member(path, _) => path,
            Subject::Note(_) => Path::new(""),
        }
    }

    fn open(&self) -> std::io::Result<AnySource> {
        Ok(match self {
            Subject::File(path) => Box::new(FileSource::open(path)?),
            Subject::Member(_, content) => Box::new(content.open()?),
            Subject::Note(text) => Box::new(NoteSource(text.clone())),
        })
    }
}

/// A match offset, and whether the search went past the end and wrapped.
type Found = std::result::Result<Option<(u64, bool)>, String>;

thread_local! {
    /// Open viewers, closed with the main window.
    static OPEN: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    /// The last text searched for, shared by all viewers.
    static LAST_FIND: RefCell<String> = const { RefCell::new(String::new()) };
}

struct Search {
    id: usize,
    cancel: Arc<AtomicBool>,
    backward: bool,
    length: u64,
    text: String,
}

struct Window {
    hwnd: HWND,
    subject: RefCell<Subject>,
    /// It is a quick view.
    quick: bool,
    viewer: RefCell<Viewer<AnySource>>,
    font: Cell<HFONT>,
    char_width: Cell<i32>,
    line_height: Cell<i32>,
    status: HWND,
    find_label: HWND,
    find_edit: HWND,
    finding: Cell<bool>,
    hbar: Cell<bool>,
    hscroll: Cell<usize>,
    search: RefCell<Option<Search>>,
    searches: Cell<usize>,
    message: RefCell<String>,
}

pub fn register_class() -> Result<()> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        // SAFETY: loads a predefined system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hIcon: crate::chrome::app_icon(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `class` and the static class name outlive the call.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

/// Opens a viewer for `subject` over the area of `near`. Fails with a readable
/// message when the file cannot be opened.
pub fn open(subject: Subject, near: HWND) -> std::result::Result<(), String> {
    let source = subject
        .open()
        .map_err(|error| format!("Cannot view {}:\n{error}", subject.path().display()))?;
    let viewer = Viewer::new(source);
    create(subject, viewer, near, false)
        .map(drop)
        .map_err(|error| format!("Cannot open a viewer window:\n{}", error.message()))
}

/// A subject opened and read as far as it is seen first, which may take a
/// while and is done on a thread.
pub struct Opened {
    subject: Subject,
    viewer: Viewer<AnySource>,
}

impl Opened {
    pub fn new(subject: Subject) -> std::io::Result<Self> {
        let mut viewer = Viewer::new(subject.open()?);
        viewer.rows(100);
        Ok(Self { subject, viewer })
    }

    pub fn note(text: &str) -> Self {
        let subject = Subject::Note(text.into());
        let viewer = Viewer::new(Box::new(NoteSource(text.into())) as AnySource);
        Self { subject, viewer }
    }
}

/// Makes an empty quick view in the main window, which places it.
pub fn create_quick(main: HWND) -> Result<HWND> {
    let Opened { subject, viewer } = Opened::note("");
    create(subject, viewer, main, true)
}

/// Gives a quick view something else to show. The same file, which changed,
/// stays where it was.
pub fn show(hwnd: HWND, loaded: Opened) {
    if let Some(window) = window_of(hwnd) {
        window.show(loaded);
    }
}

/// Closes every viewer; called when the main window goes away.
pub fn close_all() {
    let open = OPEN.with_borrow(Clone::clone);
    for hwnd in open {
        // SAFETY: destroys a viewer window of this thread; its WM_NCDESTROY
        // frees the state.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

fn create(subject: Subject, viewer: Viewer<AnySource>, near: HWND, quick: bool) -> Result<HWND> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let title = HSTRING::from(format!("{} - Viewer", subject.path().display()));
    let mut rect = RECT::default();
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: `near` is the live main window; out-parameters are valid.
    let maximized = unsafe {
        let _ = GetWindowRect(near, &mut rect);
        GetWindowPlacement(near, &mut placement).is_ok()
            && placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
    };
    let (x, y, width, height) = if rect.right > rect.left {
        (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        )
    } else {
        (CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT)
    };
    let bars = WS_VSCROLL | WS_HSCROLL | WS_CLIPCHILDREN;
    let (style, parent, id, grip) = if quick {
        let id = HMENU(QUICK_ID as *mut _);
        (WS_CHILD | bars, Some(near), Some(id), 0)
    } else {
        (WS_OVERLAPPEDWINDOW | bars, None, None, SBARS_SIZEGRIP)
    };
    // SAFETY: the class is registered; strings outlive the calls.
    let (hwnd, status, find_label, find_edit) = unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS,
            &title,
            style,
            x,
            y,
            width,
            height,
            parent,
            id,
            Some(instance.into()),
            None,
        )?;
        let child = |class: PCWSTR, style: u32, id: usize| {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                PCWSTR::null(),
                WS_CHILD | WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(instance.into()),
                None,
            )
        };
        let status = child(STATUS_CLASS, 0x1000_0000 | grip, 1)?;
        let label = child(WC_STATICW, 0, 2)?;
        let _ = SetWindowTextW(label, w!("Find:"));
        let edit = child(WC_EDITW, WS_BORDER.0 | ES_AUTOHSCROLL as u32, 3)?;
        let _ = SetWindowSubclass(edit, Some(find_proc), 0, hwnd.0 as usize);
        (hwnd, status, label, edit)
    };
    let window = Box::new(Window {
        hwnd,
        subject: RefCell::new(subject),
        quick,
        viewer: RefCell::new(viewer),
        font: Cell::new(HFONT::default()),
        char_width: Cell::new(8),
        line_height: Cell::new(16),
        status,
        find_label,
        find_edit,
        finding: Cell::new(false),
        hbar: Cell::new(true),
        hscroll: Cell::new(0),
        search: RefCell::new(None),
        searches: Cell::new(0),
        message: RefCell::new(String::new()),
    });
    // SAFETY: the pointer stays valid until WM_NCDESTROY takes it back.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(window) as isize) };
    OPEN.with_borrow_mut(|open| open.push(hwnd));
    if let Some(window) = window_of(hwnd) {
        window.update_font();
        window.layout();
    }
    crate::skin::dress(hwnd);
    if quick {
        return Ok(hwnd);
    }
    // SAFETY: shows and focuses the new window of this thread.
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if maximized {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            },
        );
        let _ = SetFocus(Some(hwnd));
    }
    Ok(hwnd)
}

fn window_of<'a>(hwnd: HWND) -> Option<&'a Window> {
    // SAFETY: zero, or the pointer stored by `create`, valid until
    // WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window).as_ref() }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: takes back the box stored by `create`; nothing else refers
        // to it once the userdata is cleared.
        unsafe {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Window;
            if !ptr.is_null() {
                let window = Box::from_raw(ptr);
                if let Some(search) = window.search.borrow().as_ref() {
                    search.cancel.store(true, Ordering::Relaxed);
                }
                let _ = DeleteObject(HGDIOBJ(window.font.get().0));
            }
        }
        OPEN.with_borrow_mut(|open| open.retain(|&h| h != hwnd));
    }
    let handled = window_of(hwnd).and_then(|window| window.handle(msg, wparam, lparam));
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// Enter and Esc in the find field.
extern "system" fn find_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    viewer: usize,
) -> LRESULT {
    let post = |message| {
        // SAFETY: posts to the viewer window that owns this edit.
        let _ =
            unsafe { PostMessageW(Some(HWND(viewer as *mut _)), message, WPARAM(0), LPARAM(0)) };
        LRESULT(0)
    };
    match msg {
        WM_KEYDOWN if wparam.0 == usize::from(VK_RETURN.0) => post(WM_APP_FIND_ACCEPT),
        WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => post(WM_APP_FIND_CANCEL),
        // Enter and Esc would beep in a single-line edit.
        WM_CHAR if matches!(wparam.0, 0x0d | 0x1b) => LRESULT(0),
        // SAFETY: forwards to the edit's own procedure.
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}

fn low_word(value: usize) -> u32 {
    (value & 0xFFFF) as u32
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

impl Window {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => {
                self.layout();
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                self.paint();
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                (self.on_key(wparam.0 as u16) || self.pass_on(wparam)).then_some(LRESULT(0))
            }
            WM_SYSKEYDOWN => self.pass_on(wparam).then_some(LRESULT(0)),
            WM_LBUTTONDOWN if self.quick => {
                // SAFETY: focuses this live window.
                let _ = unsafe { SetFocus(Some(self.hwnd)) };
                Some(LRESULT(0))
            }
            WM_SETFOCUS | WM_KILLFOCUS if self.quick && !self.finding.get() => {
                self.update_status();
                None
            }
            WM_DPICHANGED_AFTERPARENT => {
                self.update_font();
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                let delta = i32::from((wparam.0 >> 16) as u16 as i16);
                let rows = (delta.unsigned_abs() as usize * 3).div_ceil(120);
                self.scroll(|v, visible| {
                    if delta > 0 {
                        v.up(rows);
                    } else {
                        v.down(rows, visible);
                    }
                });
                Some(LRESULT(0))
            }
            WM_VSCROLL => {
                self.on_vscroll(low_word(wparam.0));
                Some(LRESULT(0))
            }
            WM_HSCROLL => {
                self.on_hscroll(low_word(wparam.0));
                Some(LRESULT(0))
            }
            WM_SETFOCUS if self.finding.get() => {
                // SAFETY: focuses a child edit of this window.
                let _ = unsafe { SetFocus(Some(self.find_edit)) };
                Some(LRESULT(0))
            }
            WM_DPICHANGED => {
                self.update_font();
                // SAFETY: lParam points at the suggested rectangle.
                unsafe {
                    let rect = &*(lparam.0 as *const RECT);
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                Some(LRESULT(0))
            }
            WM_APP_FIND_ACCEPT => {
                let text = self.find_text();
                self.hide_find();
                if !text.is_empty() {
                    LAST_FIND.with_borrow_mut(|last| *last = text);
                    self.start_search(false);
                }
                Some(LRESULT(0))
            }
            WM_APP_FIND_CANCEL => {
                self.hide_find();
                Some(LRESULT(0))
            }
            WM_APP_FOUND => {
                // SAFETY: posted only by `start_search`, which boxed it.
                let found = unsafe { Box::from_raw(lparam.0 as *mut Found) };
                self.on_found(wparam.0, *found);
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn show(&self, loaded: Opened) {
        let Opened {
            subject,
            mut viewer,
        } = loaded;
        if let Some(search) = self.search.borrow_mut().take() {
            search.cancel.store(true, Ordering::Relaxed);
        }
        let visible = self.visible();
        let old = self.subject.replace(subject);
        let same = !self.is_note() && old.path() == self.subject.borrow().path();
        let mut now = self.viewer.borrow_mut();
        viewer.set_wrap(now.wrap());
        if same {
            viewer.set_mode(now.mode());
            viewer.set_encoding(now.encoding());
            viewer.set_columns(self.columns());
            viewer.go_to(now.top(), visible);
        } else {
            self.hscroll.set(0);
        }
        *now = viewer;
        drop(now);
        self.set_message("");
        self.layout();
    }

    fn is_note(&self) -> bool {
        matches!(*self.subject.borrow(), Subject::Note(_))
    }

    /// Gives a key the quick view has no use for to the main window, if it
    /// means something there. Posted, because it may close this window.
    fn pass_on(&self, key: WPARAM) -> bool {
        if !self.quick {
            return false;
        }
        // SAFETY: messages with plain values to the live main window.
        unsafe {
            let Ok(main) = GetParent(self.hwnd) else {
                return false;
            };
            let wanted = SendMessageW(main, WM_APP_QUICK_KEY, Some(key), Some(LPARAM(0))).0 != 0;
            wanted && PostMessageW(Some(main), WM_APP_QUICK_KEY, key, LPARAM(1)).is_ok()
        }
    }

    fn update_font(&self) {
        // SAFETY: plain GDI calls on this window and a font it owns.
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd).max(96) as i32;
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
            let old = self.font.replace(font);
            if !old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
            let dc = GetDC(Some(self.hwnd));
            let previous = SelectObject(dc, HGDIOBJ(font.0));
            let mut metrics = TEXTMETRICW::default();
            let _ = GetTextMetricsW(dc, &mut metrics);
            SelectObject(dc, previous);
            ReleaseDC(Some(self.hwnd), dc);
            self.char_width.set(metrics.tmAveCharWidth.max(1));
            self.line_height
                .set((metrics.tmHeight + metrics.tmExternalLeading).max(1));
            SendMessageW(
                self.find_edit,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            SendMessageW(
                self.find_label,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        self.layout();
    }

    fn scale(&self, value: i32) -> i32 {
        // SAFETY: reads the DPI of this live window.
        value * unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32 / 96
    }

    fn client(&self) -> RECT {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid out-parameter for this live window.
        let _ = unsafe { GetClientRect(self.hwnd, &mut rect) };
        rect
    }

    fn status_height(&self) -> i32 {
        let mut rect = RECT::default();
        // SAFETY: `rect` is a valid out-parameter for a live child.
        let _ = unsafe { GetWindowRect(self.status, &mut rect) };
        rect.bottom - rect.top
    }

    fn find_height(&self) -> i32 {
        if self.finding.get() {
            self.line_height.get() + self.scale(8)
        } else {
            0
        }
    }

    /// The text area: (width, height).
    fn text_area(&self) -> (i32, i32) {
        let client = self.client();
        let height = client.bottom - self.status_height() - self.find_height();
        (client.right, height.max(0))
    }

    fn visible(&self) -> usize {
        (self.text_area().1 / self.line_height.get()).max(1) as usize
    }

    /// How many characters stand side by side.
    fn columns(&self) -> usize {
        let width = self.text_area().0 - 2 * self.scale(MARGIN);
        (width / self.char_width.get()).max(8) as usize
    }

    fn layout(&self) {
        let client = self.client();
        // SAFETY: positions child windows of this live window.
        unsafe {
            SendMessageW(self.status, WM_SIZE, None, None);
            let width = client.right;
            let parts = [width - self.scale(330), width - self.scale(80), -1];
            SendMessageW(
                self.status,
                SB_SETPARTS,
                Some(WPARAM(parts.len())),
                Some(LPARAM(parts.as_ptr() as isize)),
            );
            let row = self.find_height();
            let top = client.bottom - self.status_height() - row;
            let label = self.scale(48);
            let pad = self.scale(4);
            let _ = MoveWindow(
                self.find_label,
                pad,
                top + pad + self.scale(2),
                label,
                row - pad * 2,
                true,
            );
            let _ = MoveWindow(
                self.find_edit,
                pad + label,
                top + pad,
                (width - label - pad * 2).max(0),
                row - pad * 2,
                true,
            );
        }
        let columns = self.columns();
        if let Ok(mut viewer) = self.viewer.try_borrow_mut() {
            viewer.set_columns(columns);
        }
        self.changed();
    }

    /// Applies a movement, then refreshes the scroll bars, status and text.
    fn scroll(&self, change: impl FnOnce(&mut Viewer<AnySource>, usize)) {
        let visible = self.visible();
        if let Ok(mut viewer) = self.viewer.try_borrow_mut() {
            change(&mut viewer, visible);
        }
        self.changed();
    }

    fn changed(&self) {
        self.update_scroll_bars();
        self.update_status();
        // SAFETY: invalidates this live window.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn update_scroll_bars(&self) {
        let visible = self.visible();
        let Ok(mut viewer) = self.viewer.try_borrow_mut() else {
            return;
        };
        let len = viewer.len().max(1) as f64;
        let top = viewer.top();
        let end = viewer.rows(visible).last().map_or(top, |r| r.end);
        let whole = top == 0 && end >= viewer.len();
        let page = if whole {
            SCROLL_MAX as u32 + 1
        } else {
            (((end - top) as f64 / len) * f64::from(SCROLL_MAX)).max(1.0) as u32
        };
        let vertical = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            nMin: 0,
            nMax: SCROLL_MAX,
            nPage: page,
            nPos: (viewer.fraction() * f64::from(SCROLL_MAX)) as i32,
            ..Default::default()
        };
        let horizontal = viewer.mode() == Mode::Text && !viewer.wrap();
        drop(viewer);
        let columns =
            ((self.text_area().0 - 2 * self.scale(MARGIN)) / self.char_width.get()).max(1);
        if !horizontal {
            self.hscroll.set(0);
        }
        // SAFETY: scroll bar calls on this live window. Showing or hiding a
        // bar resizes the client area and re-enters `layout`, so no borrow
        // is held here.
        unsafe {
            SetScrollInfo(self.hwnd, SB_VERT, &vertical, true);
            if horizontal != self.hbar.get() {
                self.hbar.set(horizontal);
                let _ = ShowScrollBar(self.hwnd, SB_HORZ, horizontal);
            }
            if horizontal {
                let info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
                    nMin: 0,
                    nMax: MAX_ROW as i32,
                    nPage: columns as u32,
                    nPos: self.hscroll.get() as i32,
                    ..Default::default()
                };
                SetScrollInfo(self.hwnd, SB_HORZ, &info, true);
            }
        }
    }

    fn update_status(&self) {
        let visible = self.visible();
        let Ok(mut viewer) = self.viewer.try_borrow_mut() else {
            return;
        };
        let mode = match viewer.mode() {
            Mode::Hex => format!("Hex · {}", viewer.encoding().label()),
            Mode::Text if viewer.wrap() => format!("Text · {} · Wrap", viewer.encoding().label()),
            Mode::Text => format!("Text · {}", viewer.encoding().label()),
        };
        let percent = format!("{}%", viewer.percent(visible));
        let message = self.message.borrow();
        let info = match (viewer.error(), message.is_empty()) {
            (Some(error), _) => format!("Read error: {error}"),
            (None, false) => message.clone(),
            (None, true) if self.quick && !self.has_focus() => format!(
                "{} bytes · Tab to scroll and search here",
                text::group_digits(viewer.len(), ",")
            ),
            (None, true) => format!(
                "{} bytes · H hex · W wrap · E encoding · F7 find",
                text::group_digits(viewer.len(), ",")
            ),
        };
        drop(viewer);
        let mut parts = [info, mode, percent];
        if self.is_note() {
            parts = Default::default();
        }
        for (part, text) in parts.into_iter().enumerate() {
            let text = HSTRING::from(text);
            // SAFETY: the status bar copies the text during the call.
            unsafe {
                SendMessageW(
                    self.status,
                    SB_SETTEXTW,
                    Some(WPARAM(part)),
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
        }
    }

    fn has_focus(&self) -> bool {
        // SAFETY: asks for the focus of this thread.
        unsafe { GetFocus() == self.hwnd }
    }

    fn set_message(&self, text: impl Into<String>) {
        *self.message.borrow_mut() = text.into();
    }

    fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        let (width, height) = self.text_area();
        let line = self.line_height.get();
        let rows = (height / line + 1).max(1) as usize;
        let Ok(mut viewer) = self.viewer.try_borrow_mut() else {
            return;
        };
        let rows = viewer.rows(rows);
        drop(viewer);
        let palette = crate::skin::palette();
        let x0 = self.scale(MARGIN) - self.hscroll.get() as i32 * self.char_width.get();
        // SAFETY: standard double-buffered painting; every GDI object
        // created here is released before returning.
        unsafe {
            let dc = BeginPaint(self.hwnd, &mut ps);
            let memory = CreateCompatibleDC(Some(dc));
            let bitmap = CreateCompatibleBitmap(dc, width.max(1), height.max(1));
            let old_bitmap = SelectObject(memory, HGDIOBJ(bitmap.0));
            let old_font = SelectObject(memory, HGDIOBJ(self.font.get().0));
            let background = CreateSolidBrush(palette.window);
            let area = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            FillRect(memory, &area, background);
            let _ = DeleteObject(HGDIOBJ(background.0));
            for (i, row) in rows.iter().enumerate() {
                let y = i as i32 * line;
                let text = wide(&row.text);
                SetBkMode(memory, TRANSPARENT);
                SetTextColor(memory, palette.text);
                let _ = TextOutW(memory, x0, y, &text);
                for mark in &row.marks {
                    let before: usize =
                        row.text.chars().take(mark.start).map(char::len_utf16).sum();
                    let inside: usize = row
                        .text
                        .chars()
                        .skip(mark.start)
                        .take(mark.len())
                        .map(char::len_utf16)
                        .sum();
                    let x = x0 + extent(memory, &text[..before]);
                    SetBkMode(memory, OPAQUE);
                    SetBkColor(memory, palette.cursor);
                    SetTextColor(memory, palette.cursor_text);
                    let _ = TextOutW(memory, x, y, &text[before..before + inside]);
                }
            }
            let _ = BitBlt(dc, 0, 0, width, height, Some(memory), 0, 0, SRCCOPY);
            SelectObject(memory, old_font);
            SelectObject(memory, old_bitmap);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memory);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn on_key(&self, vk: u16) -> bool {
        // SAFETY: reads this thread's keyboard state.
        let (ctrl, shift) = unsafe {
            (
                GetKeyState(i32::from(VK_CONTROL.0)) < 0,
                GetKeyState(i32::from(VK_SHIFT.0)) < 0,
            )
        };
        let key = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk);
        let visible = self.visible();
        let page = visible.saturating_sub(1).max(1);
        match key {
            VK_ESCAPE => {
                let searching = self.search.borrow().as_ref().map(|s| s.cancel.clone());
                match searching {
                    Some(cancel) => cancel.store(true, Ordering::Relaxed),
                    None if self.quick => {
                        // SAFETY: the main window hands the focus on to the
                        // active panel.
                        let _ = unsafe { SetFocus(GetParent(self.hwnd).ok()) };
                    }
                    None => {
                        // SAFETY: closing is posted, so this window's state
                        // outlives the current message.
                        let _ = unsafe {
                            PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
                        };
                    }
                }
            }
            VK_UP => self.scroll(|v, _| v.up(1)),
            VK_DOWN => self.scroll(|v, visible| v.down(1, visible)),
            VK_PRIOR => self.scroll(|v, _| v.up(page)),
            VK_NEXT | VK_SPACE => self.scroll(|v, visible| v.down(page, visible)),
            VK_HOME => self.scroll(|v, _| v.home()),
            VK_END => self.scroll(|v, visible| v.end(visible)),
            VK_LEFT => self.scroll_columns(-4),
            VK_RIGHT => self.scroll_columns(4),
            VK_F3 => self.start_search(shift),
            VK_F7 => self.show_find(),
            _ if ctrl && vk == u16::from(b'F') => self.show_find(),
            _ if ctrl => return false,
            _ if vk == u16::from(b'H') => self.scroll(|v, _| {
                let mode = if v.mode() == Mode::Hex {
                    Mode::Text
                } else {
                    Mode::Hex
                };
                v.set_mode(mode);
            }),
            _ if vk == u16::from(b'1') => self.scroll(|v, _| v.set_mode(Mode::Text)),
            _ if vk == u16::from(b'3') => self.scroll(|v, _| v.set_mode(Mode::Hex)),
            _ if vk == u16::from(b'W') => self.scroll(|v, _| {
                let wrap = !v.wrap();
                v.set_wrap(wrap);
            }),
            _ if vk == u16::from(b'E') => {
                self.set_message("");
                self.scroll(|v, _| {
                    let next = v.encoding().next();
                    v.set_encoding(next);
                });
            }
            _ => return false,
        }
        let _ = visible;
        true
    }

    fn scroll_columns(&self, delta: i32) {
        if !self.hbar.get() {
            return;
        }
        let next = (self.hscroll.get() as i32 + delta).clamp(0, MAX_ROW as i32);
        self.hscroll.set(next as usize);
        self.changed();
    }

    fn on_vscroll(&self, code: u32) {
        let track = || {
            let mut info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_TRACKPOS,
                ..Default::default()
            };
            // SAFETY: `info` is a valid in/out parameter.
            let _ = unsafe { GetScrollInfo(self.hwnd, SB_VERT, &mut info) };
            f64::from(info.nTrackPos) / f64::from(SCROLL_MAX)
        };
        let page = self.visible().saturating_sub(1).max(1);
        match code {
            0 => self.scroll(|v, _| v.up(1)),
            1 => self.scroll(|v, visible| v.down(1, visible)),
            2 => self.scroll(|v, _| v.up(page)),
            3 => self.scroll(|v, visible| v.down(page, visible)),
            4 | 5 => {
                let fraction = track();
                self.scroll(|v, visible| v.seek_fraction(fraction, visible));
            }
            6 => self.scroll(|v, _| v.home()),
            7 => self.scroll(|v, visible| v.end(visible)),
            _ => {}
        }
    }

    fn on_hscroll(&self, code: u32) {
        let columns = (self.text_area().0 / self.char_width.get()).max(1);
        match code {
            0 => self.scroll_columns(-1),
            1 => self.scroll_columns(1),
            2 => self.scroll_columns(-columns),
            3 => self.scroll_columns(columns),
            4 | 5 => {
                let mut info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                // SAFETY: `info` is a valid in/out parameter.
                let _ = unsafe { GetScrollInfo(self.hwnd, SB_HORZ, &mut info) };
                self.hscroll.set(info.nTrackPos.max(0) as usize);
                self.changed();
            }
            _ => {}
        }
    }

    fn show_find(&self) {
        let last = LAST_FIND.with_borrow(Clone::clone);
        self.finding.set(true);
        self.layout();
        // SAFETY: child windows of this live window.
        unsafe {
            let _ = SetWindowTextW(self.find_edit, &HSTRING::from(last));
            SendMessageW(self.find_edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            let _ = ShowWindow(self.find_label, SW_SHOW);
            let _ = ShowWindow(self.find_edit, SW_SHOW);
            let _ = SetFocus(Some(self.find_edit));
        }
    }

    fn hide_find(&self) {
        if !self.finding.replace(false) {
            return;
        }
        // SAFETY: child windows of this live window.
        unsafe {
            let _ = ShowWindow(self.find_label, SW_HIDE);
            let _ = ShowWindow(self.find_edit, SW_HIDE);
            let _ = SetFocus(Some(self.hwnd));
        }
        self.layout();
    }

    fn find_text(&self) -> String {
        // SAFETY: reads the text of a live edit into a buffer of its size.
        unsafe {
            let len = GetWindowTextLengthW(self.find_edit).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(self.find_edit, &mut buf).max(0) as usize;
            String::from_utf16_lossy(&buf[..n])
        }
    }

    /// Searches for the last text, forward or backward from the current
    /// match, on a worker thread.
    fn start_search(&self, backward: bool) {
        let text = LAST_FIND.with_borrow(Clone::clone);
        if text.is_empty() {
            self.show_find();
            return;
        }
        let Ok(viewer) = self.viewer.try_borrow() else {
            return;
        };
        let encoding = viewer.encoding();
        let from = viewer.search_from(backward);
        drop(viewer);
        let Some(needle) = Needle::new(&text, encoding, false) else {
            self.set_message(format!(
                "“{text}” cannot be written in {}",
                encoding.label()
            ));
            self.changed();
            return;
        };
        if let Some(previous) = self.search.borrow_mut().take() {
            previous.cancel.store(true, Ordering::Relaxed);
        }
        let id = self.searches.get() + 1;
        self.searches.set(id);
        let cancel = Arc::new(AtomicBool::new(false));
        *self.search.borrow_mut() = Some(Search {
            id,
            backward,
            cancel: cancel.clone(),
            length: needle.byte_len(),
            text: text.clone(),
        });
        self.set_message(format!("Searching for “{text}”… (Esc stops)"));
        self.changed();
        let subject = self.subject.borrow().clone();
        let target = self.hwnd.0 as usize;
        let spawned = thread::Builder::new()
            .name("viewer-find".into())
            .spawn(move || {
                let found: Found = subject
                    .open()
                    .and_then(|mut source| {
                        let len = source.len();
                        // Wrap to the other end, keeping code-unit alignment.
                        let restart = if backward {
                            len - (len - from.min(len)) % needle.unit()
                        } else {
                            from % needle.unit()
                        };
                        match find(&mut source, &needle, from, backward, &cancel)? {
                            Some(at) => Ok(Some((at, false))),
                            None if restart != from && !cancel.load(Ordering::Relaxed) => {
                                Ok(find(&mut source, &needle, restart, backward, &cancel)?
                                    .map(|at| (at, true)))
                            }
                            None => Ok(None),
                        }
                    })
                    .map_err(|error| format!("Search failed: {error}"));
                let boxed = Box::into_raw(Box::new(found));
                // SAFETY: on success the window takes the box in WM_APP_FOUND;
                // otherwise it is reclaimed here.
                unsafe {
                    if PostMessageW(
                        Some(HWND(target as *mut _)),
                        WM_APP_FOUND,
                        WPARAM(id),
                        LPARAM(boxed as isize),
                    )
                    .is_err()
                    {
                        drop(Box::from_raw(boxed));
                    }
                }
            });
        if let Err(error) = spawned {
            self.search.borrow_mut().take();
            self.set_message(format!("Search failed: {error}"));
            self.changed();
        }
    }

    fn on_found(&self, id: usize, found: Found) {
        let search = {
            let mut current = self.search.borrow_mut();
            if current.as_ref().is_none_or(|s| s.id != id) {
                return;
            }
            current.take()
        };
        let Some(search) = search else {
            return;
        };
        let backward = search.backward;
        match found {
            Ok(Some((offset, wrapped))) => {
                self.set_message(match (wrapped, backward) {
                    (false, _) => "",
                    (true, false) => "Continued from the start",
                    (true, true) => "Continued from the end",
                });
                self.scroll(|v, visible| v.show_match(offset..offset + search.length, visible));
                return;
            }
            Ok(None) if search.cancel.load(Ordering::Relaxed) => {
                self.set_message("Search stopped");
            }
            Ok(None) => {
                self.set_message(format!("“{}” not found", search.text));
                // SAFETY: plays the system warning sound.
                let _ = unsafe { MessageBeep(MB_ICONWARNING) };
            }
            Err(message) => self.set_message(message),
        }
        self.changed();
    }
}

/// Width of `text` in pixels in the DC's font.
fn extent(dc: HDC, text: &[u16]) -> i32 {
    let mut size = SIZE::default();
    // SAFETY: `dc` is a live DC and `size` a valid out-parameter.
    let _ = unsafe { GetTextExtentPoint32W(dc, text, &mut size) };
    size.cx
}
