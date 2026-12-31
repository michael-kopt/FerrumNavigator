//! The window for one file, as text or hex: the editor behind F4, the viewer
//! behind F3, and the quick view, which is a child of the main window.
//! `ferrum_core::edit` holds what it shows and does. Everything runs on the
//! UI thread but searching and saving, which have a thread each and post
//! their results back; while a file is saved it cannot be changed.
//!
//! No `RefCell` borrow is held while messages are sent or questions asked.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use ferrum_core::edit::bytes::{Disk, Memory, Source, Stamp};
use ferrum_core::edit::document::Content;
use ferrum_core::edit::editor::columns;
use ferrum_core::edit::save::{self, Progress};
use ferrum_core::edit::{Editor, Encoding, Failure, Files, Finder, Move, Region, View, encoding};
use ferrum_core::edit::{archived, on_device};
use ferrum_core::panel::loader::online_only;
use ferrum_core::picture::{Kind, Sight};
use ferrum_core::remote::device::Shown;
use ferrum_core::text::group_digits;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_NAME_SYSTEM_DEFAULT, LOCALE_RETURN_NUMBER,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CALCRECT, DT_NOPREFIX, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW,
    ETO_CLIPPED, ETO_OPAQUE, EndPaint, ExtTextOutW, FillRect, GetDC, HDC, HFONT, HGDIOBJ,
    InvalidateRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, SetBkColor,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACE_FILE_FLAGS, ReplaceFileW,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    EM_SETSEL, SetScrollInfo, WC_BUTTONW, WC_EDITW, WC_SCROLLBARW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, IsWindowEnabled, ReleaseCapture, SetCapture, SetFocus,
    VIRTUAL_KEY, VK_ADD, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F3, VK_F7,
    VK_HOME, VK_INSERT, VK_LEFT, VK_MENU, VK_NEXT, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_DBLCLKS, CW_USEDEFAULT, CheckMenuItem, CreateCaret, CreateMenu,
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyCaret, DestroyMenu, DestroyWindow,
    ES_AUTOHSCROLL, EnableMenuItem, GWLP_USERDATA, GetClientRect, GetCursorPos, GetMenu, GetParent,
    GetScrollInfo, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, HMENU, HTCLIENT,
    IDC_ARROW, IDC_HAND, IDC_IBEAM, IsChild, IsDialogMessageW, IsIconic, KillTimer, LoadCursorW,
    MB_ICONWARNING, MF_BYCOMMAND, MF_CHECKED, MF_ENABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, MSG, MoveWindow, PostMessageW, RegisterClassExW, SB_CTL, SCROLLINFO,
    SIF_DISABLENOSCROLL, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS, SM_CXVSCROLL, SM_CYHSCROLL,
    SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetCaretPos, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowCaret, ShowWindow, TPM_RETURNCMD, TrackPopupMenuEx, WA_INACTIVE,
    WINDOW_EX_STYLE, WINDOW_STYLE, WINDOWPLACEMENT, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED,
    WM_CHAR, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DPICHANGED, WM_DPICHANGED_AFTERPARENT,
    WM_ERASEBKGND, WM_HSCROLL, WM_INITMENUPOPUP, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT,
    WM_QUERYENDSESSION, WM_SETCURSOR, WM_SETFOCUS, WM_SETFONT, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER,
    WM_VSCROLL, WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_TABSTOP,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::files::shell;
use crate::ui::clipboard;
use crate::ui::dialogs;
use crate::ui::file_dialog;
use crate::ui::menu_bar;
use crate::ui::skin;
use crate::view::picture_view::{Outcome, Picture, TIMER_FIT, TIMER_LATE, WM_APP_PICTURE};
use crate::view::viewer::{Opened, Subject};
use crate::window::find::{checked, get_text, set_text};
use crate::window::transfer::{Finished, WM_APP_TRANSFERRED};

const CLASS: PCWSTR = w!("FerrumEditor");
const VIEWER_CLASS: PCWSTR = w!("FerrumViewer");
const TITLE: &str = "Editor";
/// The quick view in the main window.
const QUICK_ID: usize = 190;
const SB_SETPARTS: u32 = 0x0404;
const SB_SETTEXTW: u32 = 0x040B;
const BM_SETCHECK: u32 = 0x00F1;
const BS_AUTOCHECKBOX: u32 = 0x0003;

/// The search is done: wParam is its number, lParam a `Box<Found>`.
const WM_APP_FOUND: u32 = WM_APP + 60;
/// The file is saved, or not: lParam is a `Box<Saved>`.
const WM_APP_SAVED: u32 = WM_APP + 61;
/// A line number is known.
const WM_APP_LINES: u32 = WM_APP + 62;

/// All places to replace are found: like `WM_APP_FOUND`, with a `Box<All>`.
const WM_APP_ALL: u32 = WM_APP + 63;
/// Something went wrong elsewhere: lParam is a `Box<String>`.
const WM_APP_SAY: u32 = WM_APP + 65;
/// A key the quick view has no use for, in wParam. Sent with lParam 0, the
/// main window answers whether it means something there; posted with 1, it
/// does it.
pub const WM_APP_QUICK_KEY: u32 = WM_APP + 23;

/// Shows how far saving is.
const TIMER_SAVE: usize = 1;
/// Scrolls while the mouse selects beyond the edge.
const TIMER_DRAG: usize = 2;

/// Scroll bar range; positions stand for shares of the file.
const SCROLL_MAX: i32 = 10_000;
const MARGIN: i32 = 4;

// Enter and Esc in the find bar.
const ID_FIND: u16 = 1;
const ID_FIND_CLOSE: u16 = 2;
const ID_FIND_TEXT: u16 = 3;
const ID_CASE: u16 = 4;
const ID_BYTES: u16 = 5;
const ID_FIND_LABEL: u16 = 6;
const ID_WITH_LABEL: u16 = 7;
const ID_WITH_TEXT: u16 = 8;
const ID_REPLACE: u16 = 9;
const ID_STATUS: u16 = 10;
const ID_ACROSS: u16 = 11;
const ID_DOWN: u16 = 12;
const ID_REPLACE_ALL: u16 = 13;

const SAVE: u16 = 100;
const SAVE_AS: u16 = 101;
const RELOAD: u16 = 102;
const CLOSE: u16 = 103;
const UNDO: u16 = 110;
const REDO: u16 = 111;
const CUT: u16 = 112;
const COPY: u16 = 113;
const PASTE: u16 = 114;
const DELETE: u16 = 115;
const SELECT_ALL: u16 = 116;
const FIND: u16 = 117;
const FIND_NEXT: u16 = 118;
const FIND_PREVIOUS: u16 = 119;
const REPLACE: u16 = 120;
const VIEW_TEXT: u16 = 130;
const VIEW_HEX: u16 = 131;
const WRAP: u16 = 132;
const VIEW_PICTURE: u16 = 133;
const ZOOM_IN: u16 = 140;
const ZOOM_OUT: u16 = 141;
const TRUE_SIZE: u16 = 142;
const TURN_LEFT: u16 = 143;
const TURN_RIGHT: u16 = 144;
const NEXT: u16 = 145;
const PREVIOUS: u16 = 146;
/// Shows in the Microsoft Store what is missing for a picture.
const GET_DECODER: u16 = 147;
/// And the number of an encoding.
const READ_AS: u16 = 200;
const CONVERT: u16 = 300;
/// With a byte-order mark.
const CONVERT_MARKED: u16 = 400;

type Found = std::result::Result<Option<(Range<u64>, bool)>, String>;
type All = std::result::Result<Option<Vec<Range<u64>>>, String>;
type Saved = (PathBuf, std::result::Result<Stamp, Failure>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Edit,
    View,
    Quick,
}

/// The bar under the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bar {
    None,
    Find,
    Replace,
}

/// Where a file is changed that is not simply on a disk.
#[derive(Clone)]
pub enum Way {
    Archive(archived::Way),
    Device,
}

/// How such a file is changed, and the window to tell about it.
#[derive(Clone)]
pub struct Packed {
    pub way: Way,
    pub main: HWND,
}

thread_local! {
    /// Open windows, closed with the main window.
    static OPEN: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    /// The last text searched for, shared by all windows, with the boxes for
    /// the case and for bytes.
    static LAST_FIND: RefCell<(String, bool, bool)> =
        const { RefCell::new((String::new(), false, false)) };
    static LAST_WITH: RefCell<String> = const { RefCell::new(String::new()) };
    /// Large files whose user knows that saving ends what can be undone.
    static TOLD: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    static WRAPS: Cell<bool> = const { Cell::new(false) };
}

struct Search {
    number: usize,
    cancel: Arc<AtomicBool>,
    text: String,
    backward: bool,
    /// All places get these bytes; nothing may change until then.
    with: Option<Vec<u8>>,
}

struct Saving {
    progress: Arc<Progress>,
    /// The window closes when it is done.
    close: bool,
}

struct Window {
    hwnd: HWND,
    role: Role,
    /// Empty for words in place of a file.
    path: RefCell<PathBuf>,
    /// The file is in an archive or on a device.
    packed: RefCell<Option<Packed>>,
    /// The file can be read again.
    on_disk: Cell<bool>,
    /// The state in which the file was read or saved.
    stamp: Cell<Option<Stamp>>,
    /// Another program changed it, which the user was told.
    changed: Cell<bool>,
    editor: RefCell<Editor>,
    font: Cell<HFONT>,
    /// The size of a character.
    cell: Cell<(i32, i32)>,
    status: HWND,
    /// The scroll bars. They are children, so that the status bar goes
    /// from edge to edge under them.
    across: HWND,
    down: HWND,
    /// Whether there is anything to scroll to the side.
    wide: Cell<bool>,
    /// Label, field and boxes.
    find_bar: [HWND; 4],
    /// Label, field and buttons.
    replace_bar: [HWND; 4],
    bar: Cell<Bar>,
    search: RefCell<Option<Search>>,
    searches: Cell<usize>,
    saving: RefCell<Option<Saving>>,
    message: RefCell<String>,
    title: RefCell<String>,
    /// The first half of a character that comes in two.
    half: Cell<Option<u16>>,
    /// The file as a picture, if it is one.
    picture: RefCell<Option<Picture>>,
    /// It is seen as one, not as text or hex.
    pictured: Cell<bool>,
    /// The height of the strip at the top that says why it is not.
    strip: Cell<i32>,
    /// The pictures to go on to.
    others: RefCell<Vec<PathBuf>>,
    /// Where the mouse holds the picture.
    held_at: Cell<Option<(i32, i32)>>,
    /// Turns of the wheel that are less than a step.
    wheel: Cell<i32>,
}

pub fn register_class() -> Result<()> {
    if let Some(ansi) = ansi_page().and_then(Encoding::of_page) {
        encoding::set_ansi(ansi);
    }
    register(CLASS)?;
    register(VIEWER_CLASS)
}

fn register(name: PCWSTR) -> Result<()> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        // SAFETY: loads a predefined system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        hIcon: crate::app::chrome::app_icon(),
        lpszClassName: name,
        ..Default::default()
    };
    // SAFETY: `class` and the static class name outlive the call.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

/// The code page of the system for programs without Unicode. `GetACP` could
/// say UTF-8, which a manifest can make the page of a process.
fn ansi_page() -> Option<u32> {
    let mut page = [0_u16; 2];
    let what = LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER;
    // SAFETY: a name of a constant; the number fits into two units.
    let written = unsafe { GetLocaleInfoEx(LOCALE_NAME_SYSTEM_DEFAULT, what, Some(&mut page)) };
    (written == 2).then(|| u32::from(page[0]) | u32::from(page[1]) << 16)
}

/// Tells a window that a line number is known.
fn wake(hwnd: HWND) -> Arc<dyn Fn() + Send + Sync> {
    let target = hwnd.0 as usize;
    Arc::new(move || {
        // SAFETY: posts a plain message; a window that is gone is refused.
        let _ = unsafe {
            let hwnd = HWND(target as *mut _);
            PostMessageW(Some(hwnd), WM_APP_LINES, WPARAM(0), LPARAM(0))
        };
    })
}

/// Reads what is needed first of a file.
fn read(path: &Path, hwnd: HWND) -> io::Result<(Editor, Stamp)> {
    let disk = Disk::open(path)?;
    let stamp = disk.stamp();
    Ok((Editor::new(Arc::new(disk), Some(wake(hwnd)))?, stamp))
}

/// Opens an editor for a file over the area of `near`, or shows the one that
/// has it already. Fails with a readable message.
pub fn open(path: &Path, near: HWND) -> std::result::Result<(), String> {
    if come_to(path) {
        return Ok(());
    }
    create(Role::Edit, near, |hwnd| {
        let (editor, stamp) = read(path, hwnd).map_err(|error| error.to_string())?;
        Ok(Start {
            stamp: Some(stamp),
            ..Start::new(path, editor)
        })
    })
    .map(drop)
    .map_err(|error| cannot_edit(path, &error))
}

pub fn cannot_edit(path: &Path, error: &str) -> String {
    format!("Cannot edit {}:\n{error}", path.shown())
}

/// The same for a file out of an archive, with the state it had there.
pub fn open_packed(
    path: &Path,
    bytes: Vec<u8>,
    stamp: Option<Stamp>,
    packed: Packed,
) -> std::result::Result<(), String> {
    if come_to(path) {
        return Ok(());
    }
    let near = packed.main;
    create(Role::Edit, near, |hwnd| {
        let editor = Editor::new(Arc::new(Memory(bytes)), Some(wake(hwnd)));
        Ok(Start {
            stamp,
            packed: Some(packed),
            on_disk: false,
            ..Start::new(path, editor.map_err(|error| error.to_string())?)
        })
    })
    .map(drop)
    .map_err(|error| cannot_edit(path, &error))
}

/// Shows the editor that has this file already, if there is one.
pub fn come_to(path: &Path) -> bool {
    let exact = ferrum_core::remote::device::abilities(path).like_unix;
    let known = OPEN.with_borrow(Clone::clone).into_iter().find(|&hwnd| {
        window_of(hwnd).is_some_and(|window| {
            let (a, b) = (window.path.borrow(), path);
            let same = match exact {
                true => *a == b,
                false => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
            };
            window.role == Role::Edit && same
        })
    });
    known.inspect(|&hwnd| come_forward(hwnd)).is_some()
}

/// Opens a viewer over the area of `near`.
pub fn open_viewer(
    mut opened: Opened,
    others: Vec<PathBuf>,
    near: HWND,
) -> std::result::Result<(), String> {
    let picture = opened.picture.take();
    let start = |_| {
        Ok(Start {
            picture,
            others,
            ..opened.into()
        })
    };
    create(Role::View, near, start).map(drop)
}

/// Makes an empty quick view in the main window, which places it.
pub fn create_quick(main: HWND) -> std::result::Result<HWND, String> {
    create(Role::Quick, main, |_| Ok(Opened::note("").into()))
}

/// Gives a quick view something else to show. The same file, which changed,
/// stays where it was.
pub fn show(hwnd: HWND, opened: Opened) {
    if let Some(window) = window_of(hwnd) {
        window.show(opened);
    }
}

/// What a new window has.
struct Start {
    path: PathBuf,
    editor: Editor,
    stamp: Option<Stamp>,
    packed: Option<Packed>,
    on_disk: bool,
    picture: Option<(Kind, Arc<dyn Source>)>,
    others: Vec<PathBuf>,
}

impl Start {
    fn new(path: &Path, editor: Editor) -> Self {
        Self {
            path: path.to_path_buf(),
            editor,
            stamp: None,
            packed: None,
            on_disk: true,
            picture: None,
            others: Vec::new(),
        }
    }
}

impl From<Opened> for Start {
    fn from(opened: Opened) -> Self {
        Self {
            on_disk: opened.on_disk,
            ..Self::new(&opened.path, opened.editor)
        }
    }
}

fn come_forward(hwnd: HWND) {
    // SAFETY: restores and raises a live window of this thread.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Gives the find bars their keys. `true` means that the message was handled.
pub fn translate(msg: &MSG) -> bool {
    let open = OPEN.with_borrow(Clone::clone);
    // SAFETY: `msg` came from GetMessageW; the windows are of this thread.
    open.into_iter().any(|hwnd| unsafe {
        IsChild(hwnd, msg.hwnd).as_bool()
            && (msg.message == WM_KEYDOWN
                && window_of(hwnd).is_some_and(|w| w.on_bar_key(VIRTUAL_KEY(msg.wParam.0 as u16)))
                || IsDialogMessageW(hwnd, msg).as_bool())
    })
}

/// Asks about what is not saved in any editor. `false` when the program has
/// to go on.
pub fn may_close_all() -> bool {
    for hwnd in OPEN.with_borrow(Clone::clone) {
        let Some(window) = window_of(hwnd) else {
            continue;
        };
        // SAFETY: asks a live window.
        let asking = !unsafe { IsWindowEnabled(hwnd) }.as_bool();
        if asking || window.saving.borrow().is_some() {
            come_forward(hwnd);
            beep();
            return false;
        }
        if !window.editor.borrow().dirty() {
            continue;
        }
        come_forward(hwnd);
        match window.ask_save() {
            None => return false,
            Some(true) if !window.save_now() => return false,
            // SAFETY: the user gave up what is in this window.
            _ => drop(unsafe { DestroyWindow(hwnd) }),
        }
    }
    true
}

/// Closes every window; called when the main window goes away.
pub fn close_all() {
    for hwnd in OPEN.with_borrow(Clone::clone) {
        // SAFETY: destroys a window of this thread; its WM_NCDESTROY frees
        // the state.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

fn create(
    role: Role,
    near: HWND,
    start: impl FnOnce(HWND) -> std::result::Result<Start, String>,
) -> std::result::Result<HWND, String> {
    let in_words = |error: windows::core::Error| error.message();
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None) }.map_err(in_words)?;
    let (mut rect, mut placement) = (
        RECT::default(),
        WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        },
    );
    // SAFETY: `near` is a live window; out-parameters are valid.
    let maximized = unsafe {
        let _ = GetWindowRect(near, &mut rect);
        GetWindowPlacement(near, &mut placement).is_ok()
            && placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
    };
    let place = if rect.right > rect.left {
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        [rect.left, rect.top, width, height]
    } else {
        [CW_USEDEFAULT; 4]
    };
    let quick = role == Role::Quick;
    let class = if role == Role::Edit {
        CLASS
    } else {
        VIEWER_CLASS
    };
    let (style, parent, menu) = if quick {
        (WS_CHILD, Some(near), HMENU(QUICK_ID as *mut _))
    } else {
        (
            WS_OVERLAPPEDWINDOW,
            None,
            build_menu(role).map_err(in_words)?,
        )
    };
    // SAFETY: the class is registered; strings outlive the calls. The window
    // owns the menu from now on.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            PCWSTR::null(),
            style | WS_CLIPCHILDREN,
            place[0],
            place[1],
            place[2],
            place[3],
            parent,
            Some(menu),
            Some(instance.into()),
            None,
        )
    }
    .map_err(in_words)?;
    let made = start(hwnd).and_then(|start| {
        let children = create_children(hwnd, !quick).map_err(in_words)?;
        Ok((start, children))
    });
    let (mut start, ([status, across, down], find_bar, replace_bar)) = match made {
        Ok(made) => made,
        Err(error) => {
            // SAFETY: destroys the window made above, which has no state yet.
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(error);
        }
    };
    if role == Role::Edit {
        start.editor.set_wrap(WRAPS.get());
    }
    let window = Box::new(Window {
        hwnd,
        role,
        path: RefCell::new(start.path),
        packed: RefCell::new(start.packed),
        on_disk: Cell::new(start.on_disk),
        stamp: Cell::new(start.stamp),
        changed: Cell::new(false),
        editor: RefCell::new(start.editor),
        font: Cell::new(HFONT::default()),
        cell: Cell::new((8, 16)),
        status,
        across,
        down,
        wide: Cell::new(true),
        find_bar,
        replace_bar,
        bar: Cell::new(Bar::None),
        search: RefCell::new(None),
        searches: Cell::new(0),
        saving: RefCell::new(None),
        message: RefCell::new(String::new()),
        title: RefCell::new(String::new()),
        half: Cell::new(None),
        picture: RefCell::new(None),
        pictured: Cell::new(false),
        strip: Cell::new(0),
        others: RefCell::new(start.others),
        held_at: Cell::new(None),
        wheel: Cell::new(0),
    });
    // SAFETY: the pointer stays valid until WM_NCDESTROY takes it back.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(window) as isize) };
    OPEN.with_borrow_mut(|open| open.push(hwnd));
    if let Some(window) = window_of(hwnd) {
        window.set_picture(start.picture, true);
        window.update_font();
    }
    skin::dress(hwnd);
    if quick {
        return Ok(hwnd);
    }
    let show = if maximized {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOWNORMAL
    };
    // SAFETY: shows and focuses the new window of this thread.
    unsafe {
        let _ = ShowWindow(hwnd, show);
        let _ = SetFocus(Some(hwnd));
    }
    // Now it has its size.
    if let Some(window) = window_of(hwnd) {
        window.with_picture(Picture::fetch);
    }
    Ok(hwnd)
}

/// The status bar and the scroll bars, the bar to find, and that to replace.
fn create_children(hwnd: HWND, grip: bool) -> Result<([HWND; 3], [HWND; 4], [HWND; 4])> {
    // SAFETY: makes children of the live window; the strings are static.
    let child = |class: PCWSTR, text: PCWSTR, style: WINDOW_STYLE, id: u16| unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            text,
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            Some(hwnd),
            Some(HMENU(usize::from(id) as *mut _)),
            None,
            None,
        )
    };
    // WS_VISIBLE and SBARS_SIZEGRIP; below SBS_VERT.
    let bar = WINDOW_STYLE(0x1000_0000 | if grip { 0x0100 } else { 0 });
    let status = child(w!("msctls_statusbar32"), w!(""), bar, ID_STATUS)?;
    let across = child(WC_SCROLLBARW, w!(""), WINDOW_STYLE(0x1000_0000), ID_ACROSS)?;
    let down = child(WC_SCROLLBARW, w!(""), WINDOW_STYLE(0x1000_0001), ID_DOWN)?;
    let field = WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
    let check = WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX);
    let find_bar = [
        child(
            WC_STATICW,
            w!("Fi&nd:"),
            WINDOW_STYLE::default(),
            ID_FIND_LABEL,
        )?,
        child(WC_EDITW, w!(""), field, ID_FIND_TEXT)?,
        child(WC_BUTTONW, w!("Match &case"), check, ID_CASE)?,
        child(WC_BUTTONW, w!("&Bytes (48 8B ??)"), check, ID_BYTES)?,
    ];
    let label = WINDOW_STYLE::default();
    let replace_bar = [
        child(WC_STATICW, w!("Re&place:"), label, ID_WITH_LABEL)?,
        child(WC_EDITW, w!(""), field, ID_WITH_TEXT)?,
        child(WC_BUTTONW, w!("&Replace"), WS_TABSTOP, ID_REPLACE)?,
        child(WC_BUTTONW, w!("Replace &all"), WS_TABSTOP, ID_REPLACE_ALL)?,
    ];
    Ok(([status, across, down], find_bar, replace_bar))
}

fn number_of(encoding: Encoding) -> u16 {
    encoding as u16
}

const UNICODE: [Encoding; 3] = [Encoding::Utf8, Encoding::Utf16Le, Encoding::Utf16Be];

type Items = [(u16, &'static str)];

const FIND_ITEMS: &Items = &[
    (FIND, "&Find...\tCtrl+F"),
    (FIND_NEXT, "Find &next\tF3"),
    (FIND_PREVIOUS, "Find pre&vious\tShift+F3"),
];
/// For the windows that change nothing, where letters are commands.
const LOOK_ITEMS: &Items = &[
    (VIEW_TEXT, "&Text\t1"),
    (VIEW_HEX, "&Hex\tH, 3"),
    (VIEW_PICTURE, "&Picture\t4"),
    (0, ""),
    (WRAP, "&Wrap long lines\tW"),
];
const PICTURE_ITEMS: &Items = &[
    (ZOOM_IN, "Zoom &in\t+"),
    (ZOOM_OUT, "Zoom &out\t-"),
    (TRUE_SIZE, "&True size, or the whole picture\tEnter"),
    (0, ""),
    (TURN_LEFT, "Turn to the &left\tL"),
    (TURN_RIGHT, "Turn to the &right\tR"),
];
/// Only in a window: a quick view follows the panel.
const OTHER_ITEMS: &Items = &[
    (0, ""),
    (NEXT, "&Next picture\tN, Page Down"),
    (PREVIOUS, "&Previous picture\tP, Page Up"),
];
const COPY_ITEMS: &Items = &[
    (COPY, "&Copy\tCtrl+C"),
    (SELECT_ALL, "Select &all\tCtrl+A"),
    (0, ""),
];

fn add(menu: HMENU, items: &[(u16, &str)]) -> Result<()> {
    for (id, text) in items {
        // SAFETY: a live menu of this thread; the string is copied.
        unsafe {
            if text.is_empty() {
                AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
            } else {
                AppendMenuW(menu, MF_STRING, usize::from(*id), &HSTRING::from(*text))?;
            }
        }
    }
    Ok(())
}

fn nest(menu: HMENU, inner: HMENU, text: &str) -> Result<()> {
    // SAFETY: live menus of this thread; `menu` destroys `inner` with itself.
    unsafe { AppendMenuW(menu, MF_POPUP, inner.0 as usize, &HSTRING::from(text)) }
}

/// The encodings to read a file as, or to convert it to.
fn add_encodings(list: HMENU, base: u16) -> Result<()> {
    for encoding in UNICODE {
        let number = number_of(encoding);
        // In UTF-16 only the mark tells the order of the bytes.
        if base == READ_AS || encoding == Encoding::Utf8 {
            add(list, &[(base + number, encoding.label())])?;
        }
        if base == CONVERT {
            let text = format!("{} with a byte-order mark", encoding.label());
            add(list, &[(CONVERT_MARKED + number, &text)])?;
        }
    }
    add(list, &[(0, "")])?;
    for (region, encodings) in encoding::GROUPS {
        // SAFETY: makes a menu of this thread.
        let group = unsafe { CreatePopupMenu()? };
        for &encoding in encodings {
            add(group, &[(base + number_of(encoding), encoding.label())])?;
        }
        nest(list, group, region)?;
    }
    Ok(())
}

/// What the right mouse button shows in a quick view, which has no bar.
fn build_popup() -> Result<HMENU> {
    // SAFETY: makes menus of this thread, which the caller destroys.
    let (menu, picture, encodings) =
        unsafe { (CreatePopupMenu()?, CreatePopupMenu()?, CreatePopupMenu()?) };
    for items in [LOOK_ITEMS, &[(0, "")], COPY_ITEMS, FIND_ITEMS, &[(0, "")]] {
        add(menu, items)?;
    }
    add_encodings(encodings, READ_AS)?;
    nest(menu, encodings, "&Encoding")?;
    add(picture, PICTURE_ITEMS)?;
    nest(menu, picture, "P&icture")?;
    Ok(menu)
}

fn build_viewer_menu() -> Result<HMENU> {
    let file: &Items = &[
        (RELOAD, "&Read again\tCtrl+R"),
        (0, ""),
        (CLOSE, "&Close\tEsc"),
    ];
    // SAFETY: makes menus of this thread, for the window.
    unsafe {
        let bar = CreateMenu()?;
        for (title, parts) in [
            ("&File", vec![file]),
            ("&Edit", vec![COPY_ITEMS, FIND_ITEMS]),
            ("&View", vec![LOOK_ITEMS]),
        ] {
            let popup = CreatePopupMenu()?;
            for items in parts {
                add(popup, items)?;
            }
            nest(bar, popup, title)?;
        }
        let encodings = CreatePopupMenu()?;
        add_encodings(encodings, READ_AS)?;
        nest(bar, encodings, "E&ncoding")?;
        let picture = CreatePopupMenu()?;
        add(picture, PICTURE_ITEMS)?;
        add(picture, OTHER_ITEMS)?;
        nest(bar, picture, "&Picture")?;
        Ok(bar)
    }
}

fn build_menu(role: Role) -> Result<HMENU> {
    if role != Role::Edit {
        return build_viewer_menu();
    }
    // SAFETY: makes menus of this thread. The bar goes to the window, which
    // destroys it with all that is in it.
    unsafe {
        let bar = CreateMenu()?;
        let menus: [(&str, &Items); 3] = [
            (
                "&File",
                &[
                    (SAVE, "&Save\tCtrl+S"),
                    (SAVE_AS, "Save &as...\tCtrl+Shift+S"),
                    (RELOAD, "&Read again\tCtrl+R"),
                    (0, ""),
                    (CLOSE, "&Close\tEsc"),
                ],
            ),
            (
                "&Edit",
                &[
                    (UNDO, "&Undo\tCtrl+Z"),
                    (REDO, "&Redo\tCtrl+Y"),
                    (0, ""),
                    (CUT, "Cu&t\tCtrl+X"),
                    (COPY, "&Copy\tCtrl+C"),
                    (PASTE, "&Paste\tCtrl+V"),
                    (DELETE, "&Delete\tDel"),
                    (SELECT_ALL, "Select &all\tCtrl+A"),
                    (0, ""),
                    (FIND, "&Find...\tCtrl+F"),
                    (FIND_NEXT, "Find &next\tF3"),
                    (FIND_PREVIOUS, "Find pre&vious\tShift+F3"),
                    (REPLACE, "R&eplace...\tCtrl+H"),
                ],
            ),
            (
                "&View",
                &[
                    (VIEW_TEXT, "&Text\tCtrl+1"),
                    (VIEW_HEX, "&Hex\tCtrl+3"),
                    (0, ""),
                    (WRAP, "&Wrap long lines\tCtrl+W"),
                ],
            ),
        ];
        for (title, items) in menus {
            let popup = CreatePopupMenu()?;
            add(popup, items)?;
            nest(bar, popup, title)?;
        }
        let popup = CreatePopupMenu()?;
        for (base, title) in [(READ_AS, "&Read as"), (CONVERT, "&Convert to")] {
            let list = CreatePopupMenu()?;
            add_encodings(list, base)?;
            nest(popup, list, title)?;
        }
        nest(bar, popup, "E&ncoding")?;
        Ok(bar)
    }
}

fn window_of<'a>(hwnd: HWND) -> Option<&'a Window> {
    // SAFETY: zero, or the pointer stored by `create`, valid until
    // WM_NCDESTROY clears it. Before that only windows of the class are asked.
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
                window.stop_search();
                let _ = DeleteObject(HGDIOBJ(window.font.get().0));
            }
        }
        OPEN.with_borrow_mut(|open| open.retain(|&h| h != hwnd));
    }
    let quick = window_of(hwnd).is_some_and(|window| window.role == Role::Quick);
    let handled = (!quick)
        .then(|| menu_bar::handle(hwnd, msg, wparam, lparam, &skin::palette()))
        .flatten()
        .or_else(|| window_of(hwnd).and_then(|window| window.handle(msg, wparam, lparam)));
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// Where the mouse is, by the parameter of its messages.
fn place(at: LPARAM) -> (i32, i32) {
    (
        i32::from(at.0 as u16 as i16),
        i32::from((at.0 >> 16) as u16 as i16),
    )
}

fn beep() {
    // SAFETY: plays the system warning sound.
    let _ = unsafe { MessageBeep(MB_ICONWARNING) };
}

fn held(key: VIRTUAL_KEY) -> bool {
    // SAFETY: reads this thread's keyboard state.
    unsafe { GetKeyState(i32::from(key.0)) < 0 }
}

/// Gives a boxed value to a window; it is freed here if that is gone.
pub fn post<T>(target: usize, msg: u32, number: usize, value: T) {
    let boxed = Box::into_raw(Box::new(value));
    // SAFETY: on success the window takes the box; otherwise nobody else has
    // it.
    unsafe {
        let hwnd = Some(HWND(target as *mut _));
        if PostMessageW(hwnd, msg, WPARAM(number), LPARAM(boxed as isize)).is_err() {
            drop(Box::from_raw(boxed));
        }
    }
}

impl Window {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let low = (wparam.0 & 0xFFFF) as u32;
        match msg {
            WM_SIZE => self.layout(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_PAINT => self.paint(),
            WM_KEYDOWN => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                let done = match self.role {
                    Role::Edit => self.on_key(key),
                    _ => self.on_view_key(key) || self.pass_on(wparam),
                };
                return done.then_some(LRESULT(0));
            }
            WM_SYSKEYDOWN => return self.pass_on(wparam).then_some(LRESULT(0)),
            WM_CONTEXTMENU if self.role == Role::Quick => self.show_popup(lparam),
            WM_CHAR if self.role != Role::Edit => {}
            WM_CHAR => self.on_char(wparam.0 as u16),
            WM_COMMAND => self.command(low as u16),
            WM_INITMENUPOPUP => {
                if self.role != Role::Quick {
                    // SAFETY: the menu of this live window.
                    self.show_state(unsafe { GetMenu(self.hwnd) });
                }
                return None;
            }
            WM_LBUTTONDOWN if self.in_strip(lparam) => self.command(GET_DECODER),
            WM_LBUTTONDOWN if self.pictured.get() => {
                // SAFETY: focuses this live window and follows the mouse
                // until the button is let go.
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                    SetCapture(self.hwnd);
                }
                self.held_at.set(Some(place(lparam)));
            }
            WM_MOUSEMOVE if self.pictured.get() => self.drag_picture(lparam),
            WM_LBUTTONDBLCLK if self.pictured.get() => {
                self.look(|sight| sight.toggle(Some(self.on_picture_at(place(lparam)))));
            }
            WM_MOUSEWHEEL if self.pictured.get() => self.on_picture_wheel(wparam, lparam),
            WM_LBUTTONDOWN => {
                // SAFETY: focuses this live window and follows the mouse
                // until the button is let go.
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                    SetCapture(self.hwnd);
                    SetTimer(Some(self.hwnd), TIMER_DRAG, 50, None);
                }
                self.point(lparam, held(VK_SHIFT));
            }
            // SAFETY: asks which window of this thread has the mouse.
            WM_MOUSEMOVE if unsafe { GetCapture() } == self.hwnd => self.point(lparam, true),
            WM_LBUTTONUP => {
                // SAFETY: gives back the mouse, if this window has it.
                let _ = unsafe { ReleaseCapture() };
            }
            WM_CAPTURECHANGED => {
                self.held_at.set(None);
                // SAFETY: a timer of this live window.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_DRAG) };
            }
            WM_LBUTTONDBLCLK => drop(self.change(Editor::select_word)),
            WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && self.missing().is_some() => {
                let mut at = POINT::default();
                // SAFETY: an out-parameter, a live window, a shared cursor.
                unsafe {
                    let _ = GetCursorPos(&mut at);
                    let _ = ScreenToClient(self.hwnd, &mut at);
                    if at.y >= self.strip.get() {
                        return None;
                    }
                    let _ = LoadCursorW(None, IDC_HAND).map(|cursor| SetCursor(Some(cursor)));
                }
                return Some(LRESULT(1));
            }
            WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && self.over_text() => {
                // SAFETY: a shared system cursor.
                unsafe {
                    let _ = LoadCursorW(None, IDC_IBEAM).map(|cursor| SetCursor(Some(cursor)));
                }
                return Some(LRESULT(1));
            }
            WM_MOUSEWHEEL => {
                let delta = i32::from((wparam.0 >> 16) as u16 as i16);
                let rows = (delta.unsigned_abs() as usize * 3).div_ceil(120) as isize;
                self.change(|editor| editor.scroll(if delta > 0 { -rows } else { rows }));
            }
            WM_VSCROLL => self.on_vscroll(low),
            WM_HSCROLL => self.on_hscroll(low),
            WM_SETFOCUS if self.bar.get() == Bar::Find => {
                // SAFETY: focuses a child of this window.
                let _ = unsafe { SetFocus(Some(self.find_bar[1])) };
            }
            WM_SETFOCUS | WM_KILLFOCUS if self.role != Role::Edit => {
                self.update_status();
                return None;
            }
            WM_SETFOCUS => {
                self.make_caret();
                self.place_caret();
            }
            WM_KILLFOCUS => {
                // SAFETY: the caret of this thread.
                let _ = unsafe { DestroyCaret() };
            }
            WM_ACTIVATE => {
                if low != WA_INACTIVE {
                    self.look_at_disk();
                }
                return None;
            }
            WM_TIMER if wparam.0 == TIMER_SAVE => self.update_status(),
            WM_TIMER if wparam.0 == TIMER_DRAG => self.drag_on(),
            WM_TIMER if wparam.0 == TIMER_FIT => self.with_picture(Picture::fetch),
            WM_TIMER if wparam.0 == TIMER_LATE => {
                self.with_picture(Picture::late);
                self.refresh();
            }
            WM_APP_PICTURE => {
                // SAFETY: posted only by a picture's thread, which boxed it.
                let outcome = unsafe { Box::from_raw(lparam.0 as *mut Outcome) };
                self.on_picture(wparam.0, *outcome);
            }
            WM_DPICHANGED => {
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
                self.update_font();
            }
            WM_DPICHANGED_AFTERPARENT => self.update_font(),
            WM_APP_LINES => self.update_status(),
            WM_APP_SAY => {
                // SAFETY: posted only by `command`, which boxed it.
                let text = unsafe { Box::from_raw(lparam.0 as *mut String) };
                self.refuse(text.replace('\n', " "));
            }
            WM_APP_FOUND => {
                // SAFETY: posted only by `start_search`, which boxed it.
                let found = unsafe { Box::from_raw(lparam.0 as *mut Found) };
                self.on_found(wparam.0, *found);
            }
            WM_APP_ALL => {
                // SAFETY: posted only by `replace_all`, which boxed it.
                let found = unsafe { Box::from_raw(lparam.0 as *mut All) };
                self.on_all_found(wparam.0, *found);
            }
            WM_APP_SAVED => {
                // SAFETY: posted only by `save`, which boxed it.
                let saved = unsafe { Box::from_raw(lparam.0 as *mut Saved) };
                self.on_saved(*saved);
            }
            WM_CLOSE => self.close(),
            WM_QUERYENDSESSION => {
                // Windows waits, and shows this window to the user.
                let busy = self.saving.borrow().is_some() || self.editor.borrow().dirty();
                return Some(LRESULT(isize::from(!busy)));
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }

    // What is on the screen.

    fn update_font(&self) {
        let (font, width, height) = crate::view::viewer::fixed_font(self.hwnd);
        self.cell.set((width, height));
        let old = self.font.replace(font);
        // SAFETY: gives live children the font; the old one is not in use any
        // more after that.
        unsafe {
            for child in self.find_bar.into_iter().chain(self.replace_bar) {
                let font = Some(WPARAM(font.0 as usize));
                SendMessageW(child, WM_SETFONT, font, Some(LPARAM(1)));
            }
            if !old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
        }
        self.layout();
        if self.has_focus() {
            self.make_caret();
            self.place_caret();
        }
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

    fn row_height(&self) -> i32 {
        self.cell.get().1 + self.scale(12)
    }

    fn bar_height(&self) -> i32 {
        self.row_height() * self.bar.get() as i32
    }

    /// The width of the bar at the side and the height of that below, which
    /// is only there when it is of use.
    fn bars(&self) -> (i32, i32) {
        if self.pictured.get() {
            return (0, 0);
        }
        // SAFETY: reads the DPI of this live window and sizes of Windows.
        let [width, height] = [SM_CXVSCROLL, SM_CYHSCROLL].map(|size| unsafe {
            GetSystemMetricsForDpi(size, GetDpiForWindow(self.hwnd).max(96))
        });
        (width, if self.wide.get() { height } else { 0 })
    }

    /// Width and height of the area with the text.
    fn area(&self) -> (i32, i32) {
        let client = self.client();
        let (side, below) = self.bars();
        let height =
            client.bottom - self.status_height() - self.bar_height() - below - self.strip.get();
        ((client.right - side).max(0), height.max(0))
    }

    /// Columns and rows that are seen as a whole.
    fn size(&self) -> (usize, usize) {
        let ((width, height), cell) = (self.area(), self.cell.get());
        let columns = (width - 2 * self.scale(MARGIN)) / cell.0;
        (columns.max(1) as usize, (height / cell.1).max(1) as usize)
    }

    fn layout(&self) {
        let client = self.client();
        self.strip.set(self.strip_height(client.right));
        // SAFETY: places children of this live window.
        unsafe {
            SendMessageW(self.status, WM_SIZE, None, None);
            let right = |width| client.right - self.scale(width);
            let parts: &[i32] = match self.role {
                Role::Edit => &[right(440), right(210), right(60), -1],
                _ => &[right(330), right(80), -1],
            };
            SendMessageW(
                self.status,
                SB_SETPARTS,
                Some(WPARAM(parts.len())),
                Some(LPARAM(parts.as_ptr() as isize)),
            );
            let bar = self.bar_height();
            let top = client.bottom - self.status_height() - bar;
            let (side, below) = self.bars();
            let (width, height) = self.area();
            let _ = MoveWindow(self.across, 0, top - below, width, below, true);
            let _ = MoveWindow(self.down, width, self.strip.get(), side, height, true);
            let row = self.row_height();
            let (pad, cell) = (self.scale(4), self.cell.get().0);
            let [label, first, second] = [9, 15, 21].map(|count| count * cell + 2 * pad);
            let field = (client.right - label - first - second - 3 * pad).max(8 * cell);
            let widths = [label, field, first, second];
            for (line, controls) in [self.find_bar, self.replace_bar].into_iter().enumerate() {
                let mut left = pad;
                let top = top + line as i32 * row + pad;
                for (i, (child, width)) in controls.into_iter().zip(widths).enumerate() {
                    let down = if i == 0 { self.scale(3) } else { 0 };
                    let height = row - 2 * pad - down;
                    // Two buttons need a gap, which boxes have.
                    let gap = if i == 1 || line == 1 { pad } else { 0 };
                    let shown = width - if i > 1 { gap } else { 0 };
                    let _ = MoveWindow(child, left, top + down, shown, height, true);
                    left += width + if i == 1 { pad } else { 0 };
                }
            }
        }
        let (width, height) = self.area();
        if self.pictured.get() {
            self.with_picture(|picture| picture.set_area((width as u32, height as u32)));
        }
        let (columns, rows) = self.size();
        self.change(|editor| editor.set_size(columns, rows));
    }

    /// Does something with the editor and shows the result.
    fn change<T>(&self, work: impl FnOnce(&mut Editor) -> T) -> Option<T> {
        // Setting the scroll bars can bring a WM_SIZE while this runs.
        let result = self.editor.try_borrow_mut().ok().map(|mut e| work(&mut e));
        self.refresh();
        result
    }

    fn refresh(&self) {
        let wide = !self.pictured.get()
            && self.editor.try_borrow().is_ok_and(|editor| {
                editor.view() == View::Text && !editor.wrap()
                    || editor.scroll_width() > self.size().0
            });
        if self.wide.replace(wide) != wide {
            // SAFETY: a child of this live window.
            let _ = unsafe { ShowWindow(self.across, if wide { SW_SHOW } else { SW_HIDE }) };
            // Which comes back here.
            return self.layout();
        }
        self.update_scroll_bars();
        self.update_title();
        self.update_status();
        self.place_caret();
        // SAFETY: invalidates this live window.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn update_scroll_bars(&self) {
        let columns = self.size().0;
        let Ok(editor) = self.editor.try_borrow() else {
            return;
        };
        let (top, end) = editor.shares();
        let (width, left) = (editor.scroll_width(), editor.left());
        drop(editor);
        let whole = top == 0.0 && end >= 1.0;
        let share = |value: f64| (value * f64::from(SCROLL_MAX)) as i32;
        let all = SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL;
        let vertical = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: all,
            nMin: 0,
            nMax: SCROLL_MAX,
            nPage: if whole {
                SCROLL_MAX as u32 + 1
            } else {
                share(end - top).max(1) as u32
            },
            nPos: share(top),
            ..Default::default()
        };
        let horizontal = SCROLLINFO {
            nMax: width.saturating_sub(1) as i32,
            nPage: columns as u32,
            nPos: left as i32,
            ..vertical
        };
        // SAFETY: the scroll bars of this live window.
        unsafe {
            SetScrollInfo(self.down, SB_CTL, &vertical, true);
            SetScrollInfo(self.across, SB_CTL, &horizontal, true);
        }
    }

    fn update_title(&self) {
        let Ok(editor) = self.editor.try_borrow() else {
            return;
        };
        let star = if editor.dirty() { "*" } else { "" };
        drop(editor);
        let what = if self.role == Role::Edit {
            TITLE
        } else {
            "Viewer"
        };
        let title = format!("{star}{} - {what}", self.path.borrow().shown());
        if *self.title.borrow() != title {
            set_text(self.hwnd, &title);
            *self.title.borrow_mut() = title;
        }
    }

    fn update_status(&self) {
        let Ok(editor) = self.editor.try_borrow() else {
            return;
        };
        if self.role != Role::Edit {
            let parts = self.viewer_status(&editor);
            drop(editor);
            return self.set_parts(&parts);
        }
        let packed = self.packed.borrow().is_some();
        let saving = self.saving.borrow().as_ref().map(|saving| {
            if packed {
                return "Saving into the archive... (Esc stops)".into();
            }
            let done = saving.progress.done.load(Ordering::Relaxed) as f64;
            let share = 100.0 * done / editor.len().max(1) as f64;
            format!("Saving: {}% (Esc stops)", share as u32)
        });
        let message = self.message.borrow().clone();
        let info = saving.unwrap_or_else(|| {
            if message.is_empty() {
                format!("{} bytes", group_digits(editor.len(), ","))
            } else {
                message
            }
        });
        let place = match editor.view() {
            View::Hex => format!("Offset {0:X} ({0})", editor.caret()),
            View::Text => {
                let (line, column) = editor.position();
                let line = line.map_or("...".into(), |line| group_digits(line, ","));
                let column = column.map_or("...".into(), |column| column.to_string());
                format!("Line {line}, column {column}")
            }
        };
        let mode = if editor.inserts() { "INS" } else { "OVR" };
        let encoding = editor.reading().encoding.name(editor.marked());
        drop(editor);
        self.set_parts(&[info, place, encoding, mode.into()]);
    }

    fn viewer_status(&self, editor: &Editor) -> [String; 3] {
        if self.path.borrow().as_os_str().is_empty() {
            return Default::default();
        }
        if self.pictured.get() {
            return self.picture_status(editor.len());
        }
        let encoding = editor.reading().encoding.label();
        let mode = match editor.view() {
            View::Hex => format!("Hex · {encoding}"),
            View::Text if editor.wrap() => format!("Text · {encoding} · Wrap"),
            View::Text => format!("Text · {encoding}"),
        };
        let percent = format!("{}%", (editor.shares().1 * 100.0) as u32);
        let message = self.message.borrow().clone();
        let size = group_digits(editor.len(), ",");
        let info = match () {
            _ if !message.is_empty() => message,
            _ if self.role == Role::Quick && !self.has_focus() => {
                format!("{size} bytes · Tab to scroll and search here")
            }
            _ => format!("{size} bytes · H hex · W wrap · E encoding · F7 find"),
        };
        [info, mode, percent]
    }

    fn set_parts(&self, parts: &[String]) {
        for (part, text) in parts.iter().enumerate() {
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

    /// Shows a message until the next key.
    fn say(&self, text: impl Into<String>) {
        *self.message.borrow_mut() = text.into();
        self.update_status();
    }

    /// The same about something that did not work.
    fn refuse(&self, text: String) {
        beep();
        self.say(text);
    }

    fn has_focus(&self) -> bool {
        // SAFETY: asks for the focus of this thread.
        unsafe { GetFocus() == self.hwnd }
    }

    fn make_caret(&self) {
        if self.role != Role::Edit {
            return;
        }
        let (width, height) = self.cell.get();
        let over = self
            .editor
            .try_borrow()
            .is_ok_and(|editor| !editor.inserts());
        let width = if over { width } else { self.scale(2) };
        // SAFETY: the caret of this window, which has the focus.
        unsafe {
            let _ = CreateCaret(self.hwnd, None, width, height);
            let _ = ShowCaret(Some(self.hwnd));
        }
    }

    fn place_caret(&self) {
        if self.role != Role::Edit || !self.has_focus() {
            return;
        }
        let rows = self.size().1;
        let Ok(editor) = self.editor.try_borrow() else {
            return;
        };
        let (_, caret) = editor.rows(rows);
        let left = editor.left();
        drop(editor);
        let cell = self.cell.get();
        let (x, y) = match caret {
            Some((row, column)) if column >= left => (
                self.scale(MARGIN) + (column - left) as i32 * cell.0,
                row as i32 * cell.1,
            ),
            // Out of sight.
            _ => (-1000, -1000),
        };
        // SAFETY: moves the caret of this thread.
        let _ = unsafe { SetCaretPos(x, y) };
    }

    fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        let (width, height) = self.area();
        let strip = self.strip.get();
        let cell = self.cell.get();
        let count = (height / cell.1 + 1) as usize;
        let (rows, left) = match self.editor.try_borrow() {
            Ok(editor) => (editor.rows(count).0, editor.left()),
            Err(_) => Default::default(),
        };
        let palette = skin::palette();
        let first = self.scale(MARGIN);
        let column = |at: usize| first + (at as i32 - left as i32) * cell.0;
        // SAFETY: standard double-buffered painting; every GDI object made
        // here is released before returning.
        unsafe {
            let dc = BeginPaint(self.hwnd, &mut ps);
            if self.pictured.get() {
                self.with_picture(|picture| picture.paint(dc, strip, palette.window));
                self.paint_rest(dc, (width, height));
                let _ = EndPaint(self.hwnd, &ps);
                return;
            }
            let memory = CreateCompatibleDC(Some(dc));
            let bitmap = CreateCompatibleBitmap(dc, width.max(1), height.max(1));
            let old_bitmap = SelectObject(memory, HGDIOBJ(bitmap.0));
            let old_font = SelectObject(memory, HGDIOBJ(self.font.get().0));
            let background = CreateSolidBrush(palette.window);
            let area = RECT {
                right: width,
                bottom: height,
                ..Default::default()
            };
            FillRect(memory, &area, background);
            let _ = DeleteObject(HGDIOBJ(background.0));
            for (i, row) in rows.iter().enumerate() {
                let y = i as i32 * cell.1;
                let mut line = Line::new(&row.text, left, cell.0);
                line.skip += first;
                let whole = RECT {
                    top: y,
                    bottom: y + cell.1,
                    ..area
                };
                SetTextColor(memory, palette.text);
                SetBkColor(memory, palette.window);
                line.draw(memory, y, whole);
                SetTextColor(memory, palette.cursor_text);
                SetBkColor(memory, palette.cursor);
                for mark in row.marks.iter().filter(|mark| mark.end > left) {
                    let marked = RECT {
                        left: column(mark.start).max(0),
                        right: column(mark.end).min(width),
                        ..whole
                    };
                    line.draw(memory, y, marked);
                }
            }
            let _ = BitBlt(dc, 0, strip, width, height, Some(memory), 0, 0, SRCCOPY);
            self.paint_rest(dc, (width, height));
            SelectObject(memory, old_font);
            SelectObject(memory, old_bitmap);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memory);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    /// What is between the controls, which are left out, and the strip.
    fn paint_rest(&self, dc: HDC, (width, height): (i32, i32)) {
        let (palette, strip) = (skin::palette(), self.strip.get());
        let client = self.client();
        // SAFETY: a live DC of the caller; what is made here is released.
        unsafe {
            let ground = CreateSolidBrush(palette.bar);
            for rest in [
                RECT {
                    bottom: strip,
                    ..client
                },
                RECT {
                    top: strip + height,
                    ..client
                },
                RECT {
                    left: width,
                    top: strip,
                    bottom: strip + height,
                    ..client
                },
            ] {
                FillRect(dc, &rest, ground);
            }
            let _ = DeleteObject(HGDIOBJ(ground.0));
            if strip > 0 {
                let pad = self.scale(6);
                let mut inside = RECT {
                    left: pad,
                    top: pad,
                    right: client.right - pad,
                    bottom: strip - pad,
                };
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, palette.warning);
                self.draw_strip(dc, &mut inside, DRAW_TEXT_FORMAT(0));
            }
        }
    }

    /// Draws the words of the strip, or measures them with DT_CALCRECT.
    fn draw_strip(&self, dc: HDC, area: &mut RECT, how: DRAW_TEXT_FORMAT) {
        let mut text: Vec<u16> = self.strip_text().encode_utf16().collect();
        // SAFETY: a live DC of the caller and a font of this window.
        unsafe {
            let old = SelectObject(dc, HGDIOBJ(self.font.get().0));
            DrawTextW(dc, &mut text, area, DT_WORDBREAK | DT_NOPREFIX | how);
            SelectObject(dc, old);
        }
    }

    fn strip_text(&self) -> String {
        let trouble = self.picture.borrow().as_ref().and_then(Picture::trouble);
        match trouble {
            Some(trouble) if trouble.store.is_some() => {
                format!(
                    "{} Click here or press G for the Microsoft Store.",
                    trouble.text
                )
            }
            Some(trouble) => trouble.text,
            None => String::new(),
        }
    }

    fn strip_height(&self, width: i32) -> i32 {
        if self.strip_text().is_empty() {
            return 0;
        }
        let pad = self.scale(6);
        let mut area = RECT {
            right: (width - 2 * pad).max(self.cell.get().0 * 10),
            ..Default::default()
        };
        // SAFETY: the DC of this live window is given back.
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            self.draw_strip(dc, &mut area, DT_CALCRECT);
            ReleaseDC(Some(self.hwnd), dc);
        }
        // Most of a low window is for the file.
        (area.bottom + 2 * pad).min(self.client().bottom / 3)
    }

    // The file as a picture.

    fn with_picture(&self, work: impl FnOnce(&Picture)) {
        if let Ok(picture) = self.picture.try_borrow()
            && let Some(picture) = picture.as_ref()
        {
            work(picture);
        }
    }

    /// Takes the file as a picture, if it is one, to be shown as that if
    /// `shown`.
    fn set_picture(&self, new: Option<(Kind, Arc<dyn Source>)>, shown: bool) {
        let before = self.picture.take().filter(|_| self.pictured.get());
        let picture = new.map(|(kind, source)| Picture::new(self.hwnd, source, kind, before));
        self.pictured.set(shown && picture.is_some());
        self.picture.replace(picture);
        self.held_at.set(None);
        if self.pictured.get() {
            self.stop_search();
            self.hide_find();
        }
    }

    fn on_picture(&self, number: usize, outcome: Outcome) {
        let taken = self.picture.borrow().as_ref().map(|picture| {
            let taken = picture.take(number, outcome);
            (taken, picture.trouble().is_some())
        });
        match taken {
            Some((true, true)) => {
                self.pictured.set(false);
                self.layout();
            }
            Some((true, false)) => self.refresh(),
            _ => {}
        }
    }

    /// The extension of Windows that the picture needs.
    fn missing(&self) -> Option<&'static str> {
        self.picture.borrow().as_ref()?.trouble()?.store
    }

    fn in_strip(&self, at: LPARAM) -> bool {
        place(at).1 < self.strip.get() && self.missing().is_some()
    }

    fn on_picture_at(&self, (x, y): (i32, i32)) -> (f64, f64) {
        (f64::from(x), f64::from(y - self.strip.get()))
    }

    /// Changes what is seen of the picture.
    fn look(&self, work: impl FnOnce(&mut Sight)) {
        self.message.borrow_mut().clear();
        self.with_picture(|picture| {
            picture.change(work);
        });
        self.refresh();
    }

    fn drag_picture(&self, at: LPARAM) {
        let (x, y) = place(at);
        let Some(from) = self.held_at.get() else {
            return;
        };
        if from != (x, y) {
            self.held_at.set(Some((x, y)));
            self.look(|sight| sight.pan(f64::from(from.0 - x), f64::from(from.1 - y)));
        }
    }

    fn on_picture_wheel(&self, wparam: WPARAM, lparam: LPARAM) {
        const NOTCH: i32 = 120;
        let turned = self.wheel.get() + i32::from((wparam.0 >> 16) as u16 as i16);
        self.wheel.set(turned % NOTCH);
        let (x, y) = place(lparam);
        let mut at = POINT { x, y };
        // SAFETY: a live window and a valid parameter.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut at) };
        let at = self.on_picture_at((at.x, at.y));
        for _ in 0..(turned / NOTCH).abs() {
            self.look(|sight| sight.zoom(turned > 0, Some(at)));
        }
    }

    fn picture_status(&self, len: u64) -> [String; 3] {
        let (mut words, mut loading) = (Default::default(), false);
        self.with_picture(|picture| {
            words = picture.words();
            loading = picture.is_loading();
        });
        let [mode, percent] = words;
        let message = self.message.borrow().clone();
        let size = group_digits(len, ",");
        let info = match () {
            _ if !message.is_empty() => message,
            _ if loading => format!("{size} bytes · Loading\u{2026}"),
            _ if self.role == Role::Quick && !self.has_focus() => {
                format!("{size} bytes · Tab to zoom here")
            }
            _ => format!("{size} bytes · + - Enter zoom · L R turn · H hex"),
        };
        [info, mode, percent]
    }

    /// The other pictures of the folder, with the place of this one.
    fn has_others(&self) -> bool {
        self.others.borrow().len() > 1
    }

    /// Goes to the next picture that can be read, or the one before.
    fn go_on(&self, forward: bool) {
        let (others, now) = (self.others.borrow(), self.path.borrow().clone());
        let at = others.iter().position(|path| *path == now);
        let next = match (at, forward) {
            (Some(at), true) => others.get(at + 1..),
            (Some(at), false) => others.get(..at),
            (None, _) => None,
        };
        let mut rest = next.unwrap_or_default().iter();
        let opened = std::iter::from_fn(|| {
            if forward {
                rest.next()
            } else {
                rest.next_back()
            }
        })
        // One that is only online is fetched when it is asked for itself.
        .filter(|path| !online_only(path))
        .find_map(|path| Opened::new(Subject::File(path.clone())).ok());
        drop(others);
        match opened {
            Some(opened) => self.show(opened),
            None if forward => self.refuse("This is the last picture".into()),
            None => self.refuse("This is the first picture".into()),
        }
    }

    // The mouse.

    fn over_text(&self) -> bool {
        if self.pictured.get() {
            return false;
        }
        let mut at = POINT::default();
        // SAFETY: an out-parameter, then a live window.
        unsafe {
            let _ = GetCursorPos(&mut at);
            let _ = ScreenToClient(self.hwnd, &mut at);
        }
        let (width, height) = self.area();
        let y = at.y - self.strip.get();
        at.x < width && (0..height).contains(&y)
    }

    fn point(&self, at: LPARAM, select: bool) {
        let (x, y) = place(at);
        let (x, y) = (x - self.scale(MARGIN), y - self.strip.get());
        if !select && !(0..self.area().1).contains(&y) {
            return;
        }
        let cell = self.cell.get();
        self.message.borrow_mut().clear();
        self.change(|editor| {
            // Between two letters the nearer gap counts, on digits the byte.
            let half = if editor.view() == View::Text {
                cell.0 / 2
            } else {
                0
            };
            let column = editor.left() as i32 + (x + half).div_euclid(cell.0);
            editor.point(
                y.div_euclid(cell.1) as isize,
                column.max(0) as usize,
                select,
            );
        });
    }

    /// The mouse may stand still beyond the edge.
    fn drag_on(&self) {
        let mut at = POINT::default();
        // SAFETY: an out-parameter, then a live window.
        unsafe {
            let _ = GetCursorPos(&mut at);
            let _ = ScreenToClient(self.hwnd, &mut at);
        }
        let (width, height) = self.area();
        let y = at.y - self.strip.get();
        if y < 0 || y >= height || at.x < 0 || at.x >= width {
            let place = (at.x & 0xFFFF) as isize | ((at.y & 0xFFFF) as isize) << 16;
            self.point(LPARAM(place), true);
        }
    }

    /// Where a scroll bar is dragged to.
    fn track(&self, across: bool) -> i32 {
        let bar = if across { self.across } else { self.down };
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_TRACKPOS,
            ..Default::default()
        };
        // SAFETY: `info` is a valid in/out parameter.
        let _ = unsafe { GetScrollInfo(bar, SB_CTL, &mut info) };
        info.nTrackPos
    }

    fn on_vscroll(&self, code: u32) {
        let page = (self.size().1 as isize - 1).max(1);
        self.change(|editor| match code {
            0 => editor.scroll(-1),
            1 => editor.scroll(1),
            2 => editor.scroll(-page),
            3 => editor.scroll(page),
            4 | 5 => editor.scroll_to(f64::from(self.track(false)) / f64::from(SCROLL_MAX)),
            6 => editor.scroll_to(0.0),
            7 => editor.scroll_to(1.0),
            _ => {}
        });
    }

    fn on_hscroll(&self, code: u32) {
        let page = self.size().0;
        self.change(|editor| {
            let left = editor.left();
            editor.scroll_columns(match code {
                0 => left.saturating_sub(1),
                1 => left + 1,
                2 => left.saturating_sub(page),
                3 => left + page,
                4 | 5 => self.track(true).max(0) as usize,
                _ => left,
            });
        });
    }

    // Keys and commands.

    fn on_key(&self, key: VIRTUAL_KEY) -> bool {
        let (ctrl, shift) = (held(VK_CONTROL), held(VK_SHIFT));
        // The right Alt is both on many keyboards and writes characters.
        if held(VK_MENU) {
            return false;
        }
        if !matches!(key, VK_CONTROL | VK_SHIFT) {
            self.message.borrow_mut().clear();
        }
        let step = match key {
            VK_LEFT if ctrl => Move::WordLeft,
            VK_RIGHT if ctrl => Move::WordRight,
            VK_HOME if ctrl => Move::First,
            VK_END if ctrl => Move::Last,
            VK_UP | VK_DOWN if ctrl => {
                let rows = if key == VK_UP { -1 } else { 1 };
                self.change(|editor| editor.scroll(rows));
                return true;
            }
            VK_LEFT => Move::Left,
            VK_RIGHT => Move::Right,
            VK_UP => Move::Up,
            VK_DOWN => Move::Down,
            VK_HOME => Move::Home,
            VK_END => Move::End,
            VK_PRIOR => Move::PageUp,
            VK_NEXT => Move::PageDown,
            _ => {
                let command = match key {
                    VK_ESCAPE => {
                        self.escape();
                        return true;
                    }
                    VK_INSERT if ctrl => COPY,
                    VK_INSERT if shift => PASTE,
                    VK_INSERT => {
                        self.change(|editor| editor.toggle_insert());
                        if self.has_focus() {
                            self.make_caret();
                            self.place_caret();
                        }
                        return true;
                    }
                    VK_DELETE if shift => CUT,
                    VK_DELETE => DELETE,
                    VK_BACK if !ctrl => {
                        self.edit(|editor| editor.delete(true));
                        return true;
                    }
                    VK_F3 if shift => FIND_PREVIOUS,
                    VK_F3 => FIND_NEXT,
                    VK_F7 => FIND,
                    _ if !ctrl => return false,
                    VIRTUAL_KEY(letter) => match u8::try_from(letter).unwrap_or(0) {
                        b'S' if shift => SAVE_AS,
                        b'S' => SAVE,
                        b'R' => RELOAD,
                        b'Z' if shift => REDO,
                        b'Z' => UNDO,
                        b'Y' => REDO,
                        b'X' => CUT,
                        b'C' => COPY,
                        b'V' => PASTE,
                        b'A' => SELECT_ALL,
                        b'F' => FIND,
                        b'1' => VIEW_TEXT,
                        b'3' => VIEW_HEX,
                        b'H' => REPLACE,
                        b'W' => WRAP,
                        _ => return false,
                    },
                };
                self.command(command);
                return true;
            }
        };
        self.change(|editor| editor.step(step, shift));
        true
    }

    /// The same where nothing is changed: the keys scroll, and letters are
    /// commands.
    fn on_view_key(&self, key: VIRTUAL_KEY) -> bool {
        let (ctrl, shift) = (held(VK_CONTROL), held(VK_SHIFT));
        let quick = self.role == Role::Quick;
        let page = (self.size().1 as isize - 1).max(1);
        let scroll = |work: &dyn Fn(&mut Editor)| {
            self.message.borrow_mut().clear();
            self.change(|editor| work(editor));
            true
        };
        if self.pictured.get()
            && let Some(done) = self.on_picture_key(key)
        {
            return done;
        }
        let aside = |by: isize| {
            scroll(&|editor| editor.scroll_columns(editor.left().saturating_add_signed(by)))
        };
        let id = match key {
            VK_ESCAPE => {
                self.escape();
                return true;
            }
            VK_UP => return scroll(&|editor| editor.scroll(-1)),
            VK_DOWN => return scroll(&|editor| editor.scroll(1)),
            VK_PRIOR => return scroll(&|editor| editor.scroll(-page)),
            VK_NEXT | VK_SPACE => return scroll(&|editor| editor.scroll(page)),
            VK_HOME => return scroll(&|editor| editor.scroll_to(0.0)),
            VK_END => return scroll(&|editor| editor.scroll_to(1.0)),
            VK_LEFT => return aside(-4),
            VK_RIGHT => return aside(4),
            VK_F3 if shift => FIND_PREVIOUS,
            VK_F3 => FIND_NEXT,
            VK_F7 => FIND,
            VK_INSERT if ctrl => COPY,
            VIRTUAL_KEY(letter) => match (u8::try_from(letter).unwrap_or(0), ctrl) {
                (b'F', true) => FIND,
                (b'A', true) => SELECT_ALL,
                // In a quick view they are for the panel when they have no
                // meaning here.
                (b'C', true) if !quick || !self.editor.borrow().selection().is_empty() => COPY,
                (b'R', true) if !quick => RELOAD,
                (b'4', false) if self.can_be_seen() => VIEW_PICTURE,
                // Also from one that cannot be shown.
                (b'N', false) if self.has_others() => NEXT,
                (b'P', false) if self.has_others() => PREVIOUS,
                (b'G', false) if self.missing().is_some() => GET_DECODER,
                (b'H', false)
                    if !self.pictured.get() && self.editor.borrow().view() == View::Hex =>
                {
                    if self.can_be_seen() {
                        VIEW_PICTURE
                    } else {
                        VIEW_TEXT
                    }
                }
                (b'H' | b'3', false) => VIEW_HEX,
                (b'1', false) => VIEW_TEXT,
                (b'W', false) => WRAP,
                (b'E', false) => {
                    let mut all = vec![
                        Encoding::Utf8,
                        Encoding::Utf16Le,
                        Encoding::Utf16Be,
                        Encoding::Windows1252,
                    ];
                    if !all.contains(&encoding::ansi()) {
                        all.push(encoding::ansi());
                    }
                    let now = self.editor.borrow().reading().encoding;
                    let at = all.iter().position(|&one| one == now);
                    let next = at.map_or(0, |at| (at + 1) % all.len());
                    READ_AS + number_of(all[next])
                }
                _ => return false,
            },
        };
        self.command(id);
        true
    }

    /// Whether it is a picture that Windows can decode, as far as is known.
    fn can_be_seen(&self) -> bool {
        let picture = self.picture.borrow();
        picture
            .as_ref()
            .is_some_and(|picture| picture.trouble().is_none())
    }

    /// The keys of a picture. `None` for those that mean the same as with
    /// text, `false` for those without a meaning.
    fn on_picture_key(&self, key: VIRTUAL_KEY) -> Option<bool> {
        let mut beyond = (false, false);
        self.with_picture(|picture| beyond = picture.beyond());
        let window = self.role == Role::View;
        let step = f64::from(self.scale(64));
        let pan = |right: f64, down: f64| {
            self.look(|sight| sight.pan(right * step, down * step));
            Some(true)
        };
        let id = match key {
            VK_LEFT if beyond.0 || !window => return pan(-1.0, 0.0),
            VK_RIGHT if beyond.0 || !window => return pan(1.0, 0.0),
            VK_UP => return pan(0.0, -1.0),
            VK_DOWN => return pan(0.0, 1.0),
            VK_NEXT | VK_SPACE | VK_RIGHT if window => NEXT,
            VK_PRIOR | VK_BACK | VK_LEFT if window => PREVIOUS,
            VK_ADD | VK_OEM_PLUS => ZOOM_IN,
            VK_SUBTRACT | VK_OEM_MINUS => ZOOM_OUT,
            VK_RETURN => TRUE_SIZE,
            VK_ESCAPE => return None,
            VIRTUAL_KEY(letter) => match (u8::try_from(letter).unwrap_or(0), held(VK_CONTROL)) {
                (b'L', false) => TURN_LEFT,
                (b'R', false) => TURN_RIGHT,
                (b'R', true) | (b'H' | b'1' | b'3' | b'N' | b'P', false) => return None,
                _ => return Some(false),
            },
        };
        self.command(id);
        Some(true)
    }

    /// Gives a key the quick view has no use for to the main window, if it
    /// means something there. Posted, because it may close this window.
    fn pass_on(&self, key: WPARAM) -> bool {
        if self.role != Role::Quick {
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

    /// Keys in the bar that a dialog does not know.
    fn on_bar_key(&self, key: VIRTUAL_KEY) -> bool {
        match key {
            VK_F3 => self.accept_find(held(VK_SHIFT)),
            VIRTUAL_KEY(letter) if held(VK_CONTROL) && !held(VK_MENU) => {
                match u8::try_from(letter).unwrap_or(0) {
                    b'H' if self.role == Role::Edit => self.show_bar(Bar::Replace),
                    b'F' => self.show_bar(self.bar.get()),
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    /// The menu of the right mouse button, or of its key.
    fn show_popup(&self, at: LPARAM) {
        let mut place = POINT {
            x: i32::from(at.0 as u16 as i16),
            y: i32::from((at.0 >> 16) as u16 as i16),
        };
        let Ok(menu) = build_popup() else {
            return;
        };
        self.show_state(menu);
        // SAFETY: a menu of this function, over this live window.
        let chosen = unsafe {
            let _ = SetFocus(Some(self.hwnd));
            if at.0 == -1 {
                let mut area = RECT::default();
                let _ = GetWindowRect(self.hwnd, &mut area);
                (place.x, place.y) = (area.left, area.top);
            }
            let flags = TPM_RETURNCMD.0;
            let chosen = TrackPopupMenuEx(menu, flags, place.x, place.y, self.hwnd, None).0;
            let _ = DestroyMenu(menu);
            chosen
        };
        if chosen != 0 {
            self.command(chosen as u16);
        }
    }

    fn on_char(&self, unit: u16) {
        // Ctrl with a letter gives the lowest ones; those are commands.
        if held(VK_CONTROL) && !held(VK_MENU) {
            return;
        }
        let half = self.half.take();
        let text = match unit {
            0x0D => {
                self.edit(Editor::new_line);
                return;
            }
            0x09 => {
                let hex = self.editor.borrow().view() == View::Hex;
                if hex {
                    self.change(|editor| {
                        editor.set_region(match editor.region() {
                            Region::Digits => Region::Characters,
                            Region::Characters => Region::Digits,
                        });
                    });
                    return;
                }
                "\t".to_owned()
            }
            0..0x20 | 0x7F => return,
            0xD800..=0xDBFF => {
                self.half.set(Some(unit));
                return;
            }
            _ => match String::from_utf16(&Vec::from_iter(half.into_iter().chain([unit]))) {
                Ok(text) => text,
                Err(_) => return,
            },
        };
        self.edit(|editor| editor.type_text(&text));
    }

    fn edit(&self, work: impl FnOnce(&mut Editor) -> std::result::Result<(), String>) {
        let replacing = |search: &Search| search.with.is_some();
        if self.role != Role::Edit
            || self.saving.borrow().is_some()
            || self.search.borrow().as_ref().is_some_and(replacing)
        {
            return beep();
        }
        if let Some(Err(reason)) = self.change(work) {
            self.refuse(reason);
        }
    }

    fn escape(&self) {
        if let Some(saving) = self.saving.borrow().as_ref() {
            saving.progress.cancel.store(true, Ordering::Relaxed);
            return;
        }
        if self.stop_search() {
            return self.say("Search stopped");
        }
        if self.bar.get() != Bar::None {
            return self.hide_find();
        }
        self.post_close();
    }

    fn post_close(&self) {
        // SAFETY: posted, so that this window outlives the message. A quick
        // view is closed by the main window, which hands the focus on to the
        // active panel.
        let _ = unsafe {
            if self.role == Role::Quick {
                SetFocus(GetParent(self.hwnd).ok()).map(drop)
            } else {
                PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
            }
        };
    }

    fn command(&self, id: u16) {
        // The fields and boxes tell what is done to them.
        if matches!(id, ID_FIND_TEXT | ID_WITH_TEXT | ID_CASE | ID_BYTES) {
            return;
        }
        let changes =
            matches!(id, SAVE | SAVE_AS | UNDO..=CUT | PASTE | DELETE | REPLACE | CONVERT..);
        if changes && self.role != Role::Edit {
            return;
        }
        let of_text = matches!(id, COPY | SELECT_ALL..=FIND_PREVIOUS | WRAP | READ_AS..CONVERT);
        if self.pictured.get() && of_text {
            return beep();
        }
        self.message.borrow_mut().clear();
        let table = |base: u16| {
            let number = usize::from(id.checked_sub(base)?);
            Encoding::ALL.get(number).copied()
        };
        match id {
            ID_FIND => self.accept_find(false),
            ID_REPLACE => self.replace_one(),
            ID_REPLACE_ALL => self.replace_all(),
            ID_FIND_CLOSE => self.hide_find(),
            SAVE => self.save(None, false),
            SAVE_AS => self.save_as(),
            RELOAD => self.reload(),
            CLOSE => self.post_close(),
            UNDO | REDO => self.edit(|editor| {
                let done = if id == UNDO {
                    editor.undo()
                } else {
                    editor.redo()
                };
                if !done {
                    beep();
                }
                Ok(())
            }),
            CUT => {
                if self.copy() {
                    self.edit(|editor| editor.delete(false));
                }
            }
            COPY => {
                self.copy();
            }
            PASTE => match clipboard::text(self.hwnd) {
                Some(text) => self.edit(|editor| editor.paste(&text)),
                None => beep(),
            },
            DELETE => self.edit(|editor| editor.delete(false)),
            SELECT_ALL => drop(self.change(Editor::select_all)),
            FIND => self.show_bar(Bar::Find),
            REPLACE => self.show_bar(Bar::Replace),
            FIND_NEXT => self.start_search(false),
            FIND_PREVIOUS => self.start_search(true),
            VIEW_PICTURE => {
                if !self.can_be_seen() {
                    return beep();
                }
                self.stop_search();
                self.hide_find();
                self.pictured.set(true);
                self.layout();
                self.with_picture(Picture::fetch);
            }
            ZOOM_IN..=GET_DECODER if self.role == Role::Edit => {}
            GET_DECODER => {
                if let Some(product) = self.missing() {
                    let page = format!("ms-windows-store://pdp/?ProductId={product}");
                    let target = self.hwnd.0 as usize;
                    shell::open(page.into(), move |error| post(target, WM_APP_SAY, 0, error));
                }
            }
            ZOOM_IN..=TURN_RIGHT if !self.pictured.get() => beep(),
            ZOOM_IN | ZOOM_OUT => self.look(|sight| sight.zoom(id == ZOOM_IN, None)),
            TRUE_SIZE => self.look(|sight| sight.toggle(None)),
            TURN_LEFT | TURN_RIGHT => self.look(|sight| sight.rotate(id == TURN_RIGHT)),
            NEXT | PREVIOUS => self.go_on(id == NEXT),
            VIEW_TEXT | VIEW_HEX => {
                if self.pictured.replace(false) {
                    self.layout();
                }
                let view = if id == VIEW_TEXT {
                    View::Text
                } else {
                    View::Hex
                };
                self.change(|editor| editor.set_view(view));
                if self.has_focus() {
                    self.make_caret();
                    self.place_caret();
                }
            }
            WRAP => {
                self.change(|editor| {
                    editor.set_wrap(!editor.wrap());
                    if self.role == Role::Edit {
                        WRAPS.set(editor.wrap());
                    }
                });
            }
            CONVERT_MARKED.. => {
                if let Some(encoding) = table(CONVERT_MARKED) {
                    self.edit(|editor| editor.convert(encoding, true));
                }
            }
            CONVERT.. => {
                if let Some(encoding) = table(CONVERT) {
                    self.edit(|editor| editor.convert(encoding, false));
                }
            }
            READ_AS.. => {
                if let Some(encoding) = table(READ_AS) {
                    self.change(|editor| editor.set_encoding(encoding));
                }
            }
            _ => {}
        }
    }

    /// Shows in the menu what can be done now and what is on.
    fn show_state(&self, bar: HMENU) {
        let Ok(editor) = self.editor.try_borrow() else {
            return;
        };
        let free = self.saving.borrow().is_none();
        let selected = !editor.selection().is_empty();
        let now = editor.reading().encoding;
        let pictured = self.pictured.get();
        // SAFETY: changes a live menu; what it lacks is passed over.
        unsafe {
            for (id, on) in [
                (SAVE, free),
                (SAVE_AS, free),
                (RELOAD, free && self.on_disk.get()),
                (UNDO, free && editor.can_undo()),
                (REDO, free && editor.can_redo()),
                (CUT, free && selected),
                (COPY, selected && !pictured),
                (PASTE, free),
                (DELETE, free),
                (SELECT_ALL, !pictured),
                (FIND, !pictured),
                (FIND_NEXT, !pictured),
                (FIND_PREVIOUS, !pictured),
                (WRAP, !pictured),
                (VIEW_PICTURE, self.can_be_seen()),
                (ZOOM_IN, pictured),
                (ZOOM_OUT, pictured),
                (TRUE_SIZE, pictured),
                (TURN_LEFT, pictured),
                (TURN_RIGHT, pictured),
                (NEXT, self.has_others()),
                (PREVIOUS, self.has_others()),
            ] {
                let state = if on { MF_ENABLED } else { MF_GRAYED };
                let _ = EnableMenuItem(bar, u32::from(id), MF_BYCOMMAND | state);
            }
            let check = |id: u16, on: bool| {
                let state = if on { MF_CHECKED } else { MF_UNCHECKED };
                CheckMenuItem(bar, u32::from(id), (MF_BYCOMMAND | state).0);
            };
            check(VIEW_TEXT, !pictured && editor.view() == View::Text);
            check(VIEW_HEX, !pictured && editor.view() == View::Hex);
            check(VIEW_PICTURE, pictured);
            check(WRAP, editor.wrap());
            for encoding in Encoding::ALL {
                check(READ_AS + number_of(encoding), encoding == now);
            }
        }
    }

    fn copy(&self) -> bool {
        let copied = {
            let editor = self.editor.borrow();
            if editor.selection().is_empty() {
                beep();
                return false;
            }
            editor.copy()
        };
        let done = copied.and_then(|text| {
            clipboard::set_text(self.hwnd, &text)
                .map_err(|error| format!("Cannot copy: {}", error.message()))
        });
        match done {
            Ok(()) => true,
            Err(reason) => {
                self.refuse(reason);
                false
            }
        }
    }

    // Finding.

    fn show_bar(&self, bar: Bar) {
        let (mut last, case, bytes) = LAST_FIND.with_borrow(Clone::clone);
        if self.bar.replace(bar) != Bar::None {
            // It keeps what is typed there now.
            last = get_text(self.find_bar[1]);
        }
        self.layout();
        let [_, field, case_box, bytes_box] = self.find_bar;
        set_text(field, &last);
        LAST_WITH.with_borrow(|with| set_text(self.replace_bar[1], with));
        // SAFETY: children of this live window.
        unsafe {
            for (child, on) in [(case_box, case), (bytes_box, bytes)] {
                SendMessageW(child, BM_SETCHECK, Some(WPARAM(usize::from(on))), None);
            }
            SendMessageW(field, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            for child in self.find_bar {
                let _ = ShowWindow(child, SW_SHOW);
            }
            for child in self.replace_bar {
                let on = bar == Bar::Replace;
                let _ = ShowWindow(child, if on { SW_SHOW } else { SW_HIDE });
            }
            let _ = SetFocus(Some(field));
        }
    }

    fn hide_find(&self) {
        if self.bar.replace(Bar::None) == Bar::None {
            return;
        }
        // SAFETY: children of this live window.
        unsafe {
            for child in self.find_bar.into_iter().chain(self.replace_bar) {
                let _ = ShowWindow(child, SW_HIDE);
            }
            let _ = SetFocus(Some(self.hwnd));
        }
        self.layout();
    }

    /// Remembers what is in the bar. `false` when there is nothing to search
    /// for.
    fn take_bar(&self) -> bool {
        let [_, field, case, bytes] = self.find_bar;
        let asked = (get_text(field), checked(case), checked(bytes));
        if asked.0.is_empty() {
            beep();
            return false;
        }
        LAST_FIND.set(asked);
        if self.bar.get() == Bar::Replace {
            LAST_WITH.set(get_text(self.replace_bar[1]));
        }
        true
    }

    fn accept_find(&self, backward: bool) {
        if self.bar.get() == Bar::None || !self.take_bar() {
            return;
        }
        if self.bar.get() == Bar::Find {
            self.hide_find();
        }
        self.start_search(backward);
    }

    fn finder(&self) -> std::result::Result<Finder, String> {
        LAST_FIND.with_borrow(|(text, case, bytes)| {
            if *bytes {
                Finder::bytes(text)
            } else {
                Finder::text(text, *case, self.editor.borrow().reading())
            }
        })
    }

    /// What was typed to find, and to put in its place.
    fn exchange(&self) -> Option<(Finder, Vec<u8>)> {
        if self.bar.get() != Bar::Replace || !self.take_bar() {
            return None;
        }
        let digits = LAST_FIND.with_borrow(|last| last.2);
        let with = LAST_WITH.with_borrow(|with| self.editor.borrow().replacement(with, digits));
        match self.finder().and_then(|finder| Ok((finder, with?))) {
            Ok(both) => Some(both),
            Err(reason) => {
                self.refuse(reason);
                None
            }
        }
    }

    /// Replaces what was found, and goes on to the next.
    fn replace_one(&self) {
        let Some((finder, with)) = self.exchange() else {
            return;
        };
        let found = {
            let editor = self.editor.borrow();
            finder.is_match(editor.content(), &editor.selection())
        };
        if found {
            self.edit(|editor| editor.replace(&with));
            if !self.message.borrow().is_empty() {
                return;
            }
        }
        self.start_search(false);
    }

    /// Looks for all places on a thread; they are replaced as one step.
    fn replace_all(&self) {
        if self.saving.borrow().is_some() {
            return beep();
        }
        let Some((finder, with)) = self.exchange() else {
            return;
        };
        let content = self.editor.borrow().content().clone();
        self.search_on_thread(false, Some(with), move |number, target, cancel| {
            let found = finder.find_all(&content, cancel);
            let found: All = found.map_err(|error| format!("Nothing was replaced: {error}"));
            post(target, WM_APP_ALL, number, found);
        });
    }

    fn on_all_found(&self, number: usize, found: All) {
        let current = self.search.borrow_mut().take_if(|s| s.number == number);
        let Some(Search { text, with, .. }) = current else {
            return;
        };
        self.message.borrow_mut().clear();
        let places = match found {
            Ok(places) => places.unwrap_or_default(),
            Err(reason) => return self.refuse(reason),
        };
        if places.is_empty() {
            return self.refuse(format!("“{text}” not found"));
        }
        self.edit(|editor| editor.replace_all(&places, &with.unwrap_or_default()));
        if self.message.borrow().is_empty() {
            self.say(match places.len() {
                1 => "1 place replaced".into(),
                count => format!("{} places replaced", group_digits(count as u64, ",")),
            });
        }
    }

    /// Whether there was one.
    fn stop_search(&self) -> bool {
        let search = self.search.borrow_mut().take();
        if let Some(search) = &search {
            search.cancel.store(true, Ordering::Relaxed);
        }
        search.is_some()
    }

    /// Searches from the caret for what was typed last, and goes on at the
    /// other end of the file.
    fn start_search(&self, backward: bool) {
        if LAST_FIND.with_borrow(|last| last.0.is_empty()) {
            return self.show_bar(Bar::Find);
        }
        let finder = match self.finder() {
            Ok(finder) => finder,
            Err(reason) => return self.refuse(reason),
        };
        let (content, from) = {
            let editor = self.editor.borrow();
            let selected = editor.selection();
            let from = match self.role {
                Role::Edit if backward => selected.start,
                Role::Edit => selected.end,
                _ => editor.seen(backward),
            };
            (editor.content().clone(), from)
        };
        self.search_on_thread(backward, None, move |number, target, cancel| {
            let other = if backward { u64::MAX } else { 0 };
            let look = |from| finder.find(&content, from, backward, cancel);
            let found: Found = look(from)
                .and_then(|hit| match hit {
                    Some(hit) => Ok(Some((hit, false))),
                    None => Ok(look(other)?.map(|hit| (hit, true))),
                })
                .map_err(|error| format!("The search failed: {error}"));
            post(target, WM_APP_FOUND, number, found);
        });
    }

    /// Runs `work` in place of the search that runs now. It gets a number
    /// and the window for its answer, and stops when it is told so.
    fn search_on_thread(
        &self,
        backward: bool,
        with: Option<Vec<u8>>,
        work: impl FnOnce(usize, usize, &AtomicBool) + Send + 'static,
    ) {
        self.stop_search();
        let text = LAST_FIND.with_borrow(|last| last.0.clone());
        let number = self.searches.get() + 1;
        self.searches.set(number);
        let cancel = Arc::new(AtomicBool::new(false));
        self.say(format!("Searching for “{text}”... (Esc stops)"));
        *self.search.borrow_mut() = Some(Search {
            number,
            cancel: cancel.clone(),
            text,
            backward,
            with,
        });
        let target = self.hwnd.0 as usize;
        let started = thread::Builder::new()
            .name("editor-find".into())
            .spawn(move || work(number, target, &cancel));
        if let Err(error) = started {
            self.stop_search();
            self.refuse(format!("The search failed: {error}"));
        }
    }

    fn on_found(&self, number: usize, found: Found) {
        let current = self.search.borrow_mut().take_if(|s| s.number == number);
        let Some(search) = current else {
            return;
        };
        self.message.borrow_mut().clear();
        match found {
            Ok(Some((range, wrapped))) => {
                // It may have been edited meanwhile.
                self.change(|editor| {
                    let len = editor.len();
                    editor.select(range.start.min(len)..range.end.min(len));
                });
                if wrapped {
                    self.say(if search.backward {
                        "Continued from the end"
                    } else {
                        "Continued from the start"
                    });
                }
            }
            Ok(None) => self.refuse(format!("“{}” not found", search.text)),
            Err(reason) => self.refuse(reason),
        }
    }

    // The file.

    fn look_at_disk(&self) {
        let ours = self.role == Role::Edit && self.on_disk.get();
        if !ours || self.saving.borrow().is_some() || self.changed.get() {
            return;
        }
        let now = Stamp::of(&self.path.borrow());
        if now.as_ref().is_ok_and(|now| Some(*now) == self.stamp.get()) {
            return;
        }
        let Ok(dirty) = self.editor.try_borrow().map(|editor| editor.dirty()) else {
            return;
        };
        if now.is_ok() && !dirty {
            if self.read_again().is_ok() {
                self.say("Read again: another program changed the file");
            }
            return;
        }
        self.changed.set(true);
        self.refuse(match now {
            Ok(_) => "Another program changed the file".into(),
            Err(_) => "The file is no longer there".into(),
        });
    }

    fn read_again(&self) -> io::Result<()> {
        let path = self.path.borrow().clone();
        if self.role != Role::Edit {
            self.show(Opened::new(Subject::File(path))?);
            return Ok(());
        }
        let (editor, stamp) = read(&path, self.hwnd)?;
        self.stop_search();
        self.stamp.set(Some(stamp));
        self.changed.set(false);
        self.editor.replace_with(|old| editor.like(old));
        self.refresh();
        Ok(())
    }

    /// Shows something else in a viewer.
    fn show(&self, opened: Opened) {
        self.stop_search();
        self.message.borrow_mut().clear();
        let old = self.path.replace(opened.path);
        let same = !old.as_os_str().is_empty() && old == *self.path.borrow();
        self.on_disk.set(opened.on_disk);
        // A picture that is looked at as hex stays that when it changes.
        let as_hex = same && !self.pictured.get() && self.can_be_seen();
        self.set_picture(opened.picture, !as_hex);
        self.editor.replace_with(|now| {
            let mut editor = opened.editor;
            if same {
                return editor.like(now);
            }
            editor.set_wrap(now.wrap());
            editor
        });
        self.layout();
        if self.pictured.get() {
            self.with_picture(Picture::fetch);
        }
    }

    fn reload(&self) {
        if self.saving.borrow().is_some() || !self.on_disk.get() {
            return beep();
        }
        if self.editor.borrow().dirty() {
            let text = format!(
                "Read {} again?\n\nThe changes that are not saved are lost.",
                self.path.borrow().shown()
            );
            if !dialogs::ask(self.hwnd, TITLE, &text, dialogs::Weight::Careful) {
                return;
            }
        }
        if let Err(error) = self.read_again() {
            self.refuse(format!("Cannot read the file: {error}"));
        }
    }

    fn save_as(&self) {
        if self.saving.borrow().is_some() {
            return beep();
        }
        let mut path = self.path.borrow().clone();
        if self.packed.borrow().is_some() {
            // Beside the archive.
            let name = path.file_name().unwrap_or_default();
            let folder = path.ancestors().find(|folder| folder.is_dir());
            path = folder.unwrap_or(Path::new("")).join(name);
        }
        if let Some(path) = file_dialog::ask_save_as(self.hwnd, &path) {
            self.save(Some(path), false);
        }
    }

    /// Starts to save, to another file if one is given.
    fn save(&self, other: Option<PathBuf>, close: bool) {
        if self.saving.borrow().is_some() {
            return beep();
        }
        if !close && self.editor.borrow().forgets() && !self.accept_forgetting() {
            return;
        }
        // The dialog asked already whether another file is to be replaced.
        let expected = if other.is_none() {
            self.stamp.get()
        } else {
            None
        };
        self.save_to(
            other.unwrap_or_else(|| self.path.borrow().clone()),
            expected,
            close,
        );
    }

    /// Says once for each file that saving ends what can be undone.
    fn accept_forgetting(&self) -> bool {
        let path = self.path.borrow().clone();
        if TOLD.with_borrow(|told| told.contains(&path)) {
            return true;
        }
        let text = format!(
            "Save {}?\n\nThis file is larger than 32 MB. Once it is saved, the changes made so \
             far can no longer be undone.\n\nThis is asked only once for this file.",
            path.shown()
        );
        let accepted = dialogs::ask(self.hwnd, TITLE, &text, dialogs::Weight::Plain);
        if accepted {
            TOLD.with_borrow_mut(|told| told.push(path));
        }
        accepted
    }

    /// How to save to this path, if it is the file that is not simply on a disk.
    fn way_to(&self, path: &Path) -> Option<Way> {
        let packed = self.packed.borrow();
        let packed = packed.as_ref().filter(|_| *self.path.borrow() == path);
        packed.map(|packed| packed.way.clone())
    }

    fn save_to(&self, path: PathBuf, expected: Option<Stamp>, close: bool) {
        let content = self.editor.borrow().content().clone();
        let progress = Arc::new(Progress::default());
        *self.saving.borrow_mut() = Some(Saving {
            progress: progress.clone(),
            close,
        });
        let target = self.hwnd.0 as usize;
        let way = self.way_to(&path);
        let started = thread::Builder::new()
            .name("editor-save".into())
            .spawn(move || {
                let result = write(&content, &path, expected, way.as_ref(), &progress);
                // The window opens the file anew: nothing here may hold it.
                drop(content);
                post(target, WM_APP_SAVED, 0, (path, result));
            });
        match started {
            Ok(_) => {
                // SAFETY: a timer of this live window.
                unsafe { SetTimer(Some(self.hwnd), TIMER_SAVE, 200, None) };
            }
            Err(error) => {
                self.saving.take();
                self.refuse(format!("Cannot save: {error}"));
            }
        }
    }

    fn on_saved(&self, (path, result): Saved) {
        // SAFETY: a timer of this live window.
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_SAVE) };
        let close = self.saving.take().is_some_and(|saving| saving.close);
        match result {
            Ok(stamp) => {
                if let Err(error) = self.go_on_with(path, stamp) {
                    return self.warn(&error);
                }
                if close {
                    self.post_close();
                }
            }
            Err(Failure::Cancelled) => self.say("Not saved: stopped"),
            Err(Failure::Changed) => {
                let text = format!(
                    "Replace {}?\n\nAnother program changed the file since it was read here. What \
                     that wrote is lost.",
                    path.shown()
                );
                if dialogs::ask(self.hwnd, TITLE, &text, dialogs::Weight::Careful) {
                    self.save_to(path, None, close);
                } else {
                    self.update_status();
                }
            }
            Err(Failure::Failed(reason)) => {
                self.update_status();
                self.warn(&not_saved(&path, &reason));
            }
        }
    }

    /// The content is in this file now.
    fn go_on_with(&self, path: PathBuf, stamp: Stamp) -> std::result::Result<(), String> {
        if self.way_to(&path).is_some() {
            self.stamp.set(Some(stamp));
            self.change(|editor| editor.saved(None));
            self.say("Saved");
            self.tell_main(&path);
            return Ok(());
        }
        let disk = Disk::open(&path)
            .map_err(|error| format!("{} cannot be read again:\n{error}", path.shown()))?;
        self.stamp.set(Some(disk.stamp()));
        self.changed.set(false);
        self.packed.take();
        self.on_disk.set(true);
        *self.path.borrow_mut() = path;
        self.change(|editor| editor.saved(Some(Arc::new(disk))));
        self.say("Saved");
        Ok(())
    }

    /// The panels that show the archive read it again.
    fn tell_main(&self, path: &Path) {
        let packed = self.packed.borrow();
        let (Some(packed), Some(folder)) = (packed.as_ref(), path.parent()) else {
            return;
        };
        let finished = Finished {
            folder: folder.to_path_buf(),
            target: folder.to_path_buf(),
            names: Vec::from_iter(path.file_name().map(Into::into)),
            done: Vec::new(),
            renamed: None,
            left: None,
        };
        post(packed.main.0 as usize, WM_APP_TRANSFERRED, 0, finished);
    }

    /// Saves while the program waits, because it ends.
    fn save_now(&self) -> bool {
        let path = self.path.borrow().clone();
        let content = self.editor.borrow().content().clone();
        let (stamp, way) = (self.stamp.get(), self.way_to(&path));
        let result = write(&content, &path, stamp, way.as_ref(), &Progress::default());
        let reason = match result {
            Ok(_) => return true,
            Err(Failure::Changed) => "another program changed the file".into(),
            Err(Failure::Cancelled) => "it was stopped".into(),
            Err(Failure::Failed(reason)) => reason,
        };
        self.warn(&not_saved(&path, &reason));
        false
    }

    fn warn(&self, text: &str) {
        dialogs::warn(self.hwnd, TITLE, text);
    }

    /// Whether to save; `None` to go on editing.
    fn ask_save(&self) -> Option<bool> {
        let path = self.path.borrow().clone();
        let text = format!("Save the changes?\n\n{}", path.shown());
        dialogs::ask_save(self.hwnd, TITLE, &text)
    }

    fn close(&self) {
        if let Some(saving) = self.saving.borrow_mut().as_mut() {
            saving.close = true;
            return;
        }
        let dirty = self.editor.borrow().dirty();
        match if dirty { self.ask_save() } else { Some(false) } {
            None => {}
            Some(true) => self.save(None, true),
            Some(false) => {
                // SAFETY: the last thing this window does.
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
        }
    }
}

/// Saves to a file, or into an archive.
fn write(
    content: &Content,
    path: &Path,
    expected: Option<Stamp>,
    way: Option<&Way>,
    progress: &Progress,
) -> std::result::Result<Stamp, Failure> {
    match way {
        Some(Way::Archive(way)) => archived::save(content, path, expected, way, progress),
        Some(Way::Device) => on_device::save(content, path, expected, progress),
        None => save::save(content, path, expected, &FILES, progress),
    }
}

fn not_saved(path: &Path, reason: &str) -> String {
    format!(
        "{} was not saved.\n\n{reason}\n\nThe changes are still in the editor. File > Save as \
         writes them to another file.",
        path.shown()
    )
}

/// A row for `ExtTextOutW`, each character in its columns.
struct Line {
    units: Vec<u16>,
    widths: Vec<i32>,
    /// Where it starts: what is scrolled past far to the left is left out.
    skip: i32,
}

impl Line {
    fn new(text: &str, left: usize, cell: i32) -> Self {
        let (mut units, mut widths) = (Vec::new(), Vec::new());
        let mut column = 0;
        let mut skip = None;
        for c in text.chars() {
            let width = columns(c);
            if column + width > left {
                skip.get_or_insert((column as i32 - left as i32) * cell);
                let mut pair = [0; 2];
                let pair = c.encode_utf16(&mut pair);
                widths.extend([width as i32 * cell, 0].iter().take(pair.len()));
                units.extend_from_slice(pair);
            }
            column += width;
            // No screen is wider.
            if units.len() > 2000 {
                break;
            }
        }
        Self {
            units,
            widths,
            skip: skip.unwrap_or(0),
        }
    }

    /// Fills `area` and draws what of the row is in it.
    fn draw(&self, dc: HDC, y: i32, area: RECT) {
        // SAFETY: a live DC of the caller; both lists are of the stated length.
        let _ = unsafe {
            ExtTextOutW(
                dc,
                self.skip,
                y,
                ETO_CLIPPED | ETO_OPAQUE,
                Some(&area),
                PCWSTR(self.units.as_ptr()),
                self.units.len() as u32,
                Some(self.widths.as_ptr()),
            )
        };
    }
}

// What saving needs from Windows.

const FILES: Files = Files { replace, links };

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// An old file passes on its permissions, attributes, streams and time of
/// creation.
fn replace(new: &Path, target: &Path) -> io::Result<()> {
    /// What file systems answer that cannot do that.
    const CANNOT: [i32; 3] = [1, 50, 87];
    let there = target.exists();
    let (new, target) = (wide(new), wide(target));
    let (new, target) = (PCWSTR(new.as_ptr()), PCWSTR(target.as_ptr()));
    let in_words = |error: windows::core::Error| match error.code().0 as u32 {
        code if code >> 16 == 0x8007 => io::Error::from_raw_os_error((code & 0xFFFF) as i32),
        _ => io::Error::other(error.message()),
    };
    // SAFETY: both strings end with a zero and outlive the calls.
    unsafe {
        if there {
            let result = ReplaceFileW(target, new, None, REPLACE_FILE_FLAGS(0), None, None);
            match result.map_err(in_words) {
                Err(error) if error.raw_os_error().is_some_and(|e| CANNOT.contains(&e)) => {}
                other => return other,
            }
        }
        let how = MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING;
        MoveFileExW(new, target, how).map_err(in_words)
    }
}

fn links(path: &Path) -> u32 {
    let Ok(file) = File::open(path) else {
        return 1;
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open during the call; `info` is a live
    // out-parameter.
    let result = unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) };
    result.map_or(1, |()| info.nNumberOfLinks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn saving_keeps_the_streams_and_names_of_a_file() {
        let folder = ferrum_core::testing::temp_root().join("editor-save");
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a.txt");
        fs::write(&path, "old").unwrap();
        let stream = folder.join("a.txt:note");
        fs::write(&stream, "kept").unwrap();
        let save_text = |text: &str| {
            let mut editor = Editor::new(Arc::new(Disk::open(&path).unwrap()), None);
            let editor = editor.as_mut().unwrap();
            editor.type_text(text).unwrap();
            let progress = Progress::default();
            save::save(editor.content(), &path, None, &FILES, &progress).unwrap();
        };
        save_text("new ");
        assert_eq!(fs::read(&path).unwrap(), b"new old");
        assert_eq!(fs::read(&stream).unwrap(), b"kept");
        // Another name of the file has the same content afterwards.
        let other = folder.join("b.txt");
        fs::hard_link(&path, &other).unwrap();
        save_text("very ");
        assert_eq!(fs::read(&other).unwrap(), b"very new old");
        assert_eq!(links(&path), 2);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        fs::remove_dir_all(&folder).unwrap();
        assert!(ansi_page().is_some_and(|page| page > 0));
    }

    #[test]
    fn a_row_is_drawn_from_the_first_visible_column() {
        let line = Line::new("a漢b😀", 2, 10);
        // Half of the wide character is still seen.
        assert_eq!(line.skip, -10);
        assert_eq!(line.widths, [20, 10, 20, 0]);
        assert_eq!(line.units.len(), 4);
    }
}
