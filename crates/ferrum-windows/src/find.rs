//! Alt+F7 find files: one top-level window with the search fields, a
//! results list and a status bar. The search itself runs in
//! `ferrum_core::search` on a worker thread that posts `WM_APP_SEARCH` here
//! when results arrive.
//!
//! Keys (the main message loop passes this window's messages through
//! `IsDialogMessageW`, so Tab, Alt+letter, Enter and Esc work as in a
//! dialog): Enter starts the search, or goes to the selected result when
//! the list has the focus. Esc stops a running search, otherwise closes.
//! In the list F3 views and F4 edits the selected file.
//!
//! Going to a result, editing one, and showing all of them in a panel are
//! done by the main window: this window posts it the path or the list in a
//! box (`WM_APP_GOTO`, `WM_APP_EDIT`, `WM_APP_FEED`).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use ferrum_core::search::{self, Hit, Query, Search, Summary, TextQuery, When};
use ferrum_core::{Found, text};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, HBRUSH, HFONT, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
use windows::Win32::UI::Controls::{
    EM_SETSEL, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW,
    LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVM_SETITEMSTATE,
    LVN_GETDISPINFOW, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA,
    LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL,
    NM_DBLCLK, NMHDR, NMLVDISPINFOW, WC_BUTTONW, WC_EDITW, WC_LISTVIEWW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_F3, VK_F4, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL, GWLP_USERDATA,
    GetClientRect, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, HMENU,
    IDC_ARROW, IsChild, IsDialogMessageW, IsIconic, KillTimer, LoadCursorW, MB_ICONWARNING, MB_OK,
    MSG, MessageBoxW, MoveWindow, NONCLIENTMETRICSW, PostMessageW, RegisterClassExW,
    SPI_GETNONCLIENTMETRICS, SW_RESTORE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DPICHANGED,
    WM_KEYDOWN, WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW,
    WS_CHILD, WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW,
    WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::format;
use crate::fs_enum::{FindFileEnumerator, filetime_to_system};
use crate::panel_view::Palette;
use crate::viewer;

/// To the main window: lParam is a `Box<PathBuf>`; show that file in the
/// active panel.
pub const WM_APP_GOTO: u32 = WM_APP + 30;
/// To the main window: lParam is a `Box<PathBuf>`; open it in the editor.
pub const WM_APP_EDIT: u32 = WM_APP + 31;
/// To the main window: lParam is a `Box<Found>`; list it in the active
/// panel.
pub const WM_APP_FEED: u32 = WM_APP + 33;
/// From the search thread: results or the end are waiting.
const WM_APP_SEARCH: u32 = WM_APP + 32;

const CLASS: PCWSTR = w!("FerrumFind");
const STATUS_CLASS: PCWSTR = w!("msctls_statusbar32");
const SB_SETTEXTW: u32 = 0x040B;
const SBARS_SIZEGRIP: u32 = 0x0100;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const SS_CENTERIMAGE: u32 = 0x0200;
const PROGRESS_TIMER: usize = 1;

// Control ids. Enter and Esc in a dialog-like window arrive as IDOK and
// IDCANCEL, so Start and Close use those.
const ID_START: u16 = 1;
const ID_CLOSE: u16 = 2;
const ID_ROOT: u16 = 101;
const ID_SUBFOLDERS: u16 = 102;
const ID_NAMES: u16 = 104;
const ID_TEXT: u16 = 106;
const ID_CASE: u16 = 107;
const ID_MIN: u16 = 109;
const ID_MAX: u16 = 111;
const ID_AFTER: u16 = 113;
const ID_BEFORE: u16 = 115;
const ID_STOP: u16 = 120;
const ID_GOTO: u16 = 121;
const ID_FEED: u16 = 122;
const ID_LIST: u16 = 130;
const ID_STATUS: u16 = 131;

const COLUMNS: [(&str, i32, bool); 4] = [
    ("Name", 220, false),
    ("Folder", 330, false),
    ("Size", 90, true),
    ("Modified", 130, false),
];

thread_local! {
    /// The one find window, if open.
    static OPEN: Cell<Option<HWND>> = const { Cell::new(None) };
}

struct Controls {
    root: HWND,
    subfolders: HWND,
    names: HWND,
    text: HWND,
    case: HWND,
    min: HWND,
    max: HWND,
    after: HWND,
    before: HWND,
    stop: HWND,
    list: HWND,
    status: HWND,
    /// Every child with its layout slot, for fonts.
    all: Vec<HWND>,
    labels: [HWND; 8],
    buttons: [HWND; 5],
}

struct Finder {
    hwnd: HWND,
    main: HWND,
    palette: Cell<Palette>,
    separator: String,
    controls: Controls,
    font: Cell<HFONT>,
    hits: RefCell<Vec<Hit>>,
    search: RefCell<Option<Search>>,
    /// The folders of the last search and what it looked for.
    searched: RefCell<(Vec<PathBuf>, String)>,
    /// The last search ended by itself and could read everything.
    complete: Cell<bool>,
    /// The control that had the focus when the window was deactivated.
    last_focus: Cell<Option<HWND>>,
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
        hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as usize as *mut _),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `class` and the static class name outlive the call.
    if unsafe { RegisterClassExW(&class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

/// Opens the find window, or brings back the open one with its results.
/// `folder` (the active panel's location) fills "Search in" unless a
/// search is running.
pub fn open(folder: Option<&Path>, palette: Palette, separator: &str, main: HWND) {
    let hwnd = match OPEN.get() {
        Some(hwnd) => hwnd,
        None => match create(palette, separator, main) {
            Ok(hwnd) => hwnd,
            Err(_) => return,
        },
    };
    let Some(finder) = finder_of(hwnd) else {
        return;
    };
    finder.palette.set(palette);
    if let Some(folder) = folder
        && finder.search.borrow().is_none()
    {
        set_text(finder.controls.root, &folder.display().to_string());
    }
    // SAFETY: shows, raises and focuses this thread's live window.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(finder.controls.names));
        SendMessageW(
            finder.controls.names,
            EM_SETSEL,
            Some(WPARAM(0)),
            Some(LPARAM(-1)),
        );
    }
}

/// Gives the find window its dialog keys. Call for every message before
/// translating it; `true` means the message was handled.
pub fn translate(msg: &MSG) -> bool {
    let Some(hwnd) = OPEN.get() else {
        return false;
    };
    // SAFETY: `msg` came from GetMessageW; `hwnd` is a live window of this
    // thread. Only messages for it or its children are taken.
    unsafe { IsDialogMessageW(hwnd, msg).as_bool() }
}

/// Closes the find window; called when the main window goes away.
pub fn close() {
    if let Some(hwnd) = OPEN.get() {
        // SAFETY: destroys this thread's window; WM_NCDESTROY frees it.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

fn create(palette: Palette, separator: &str, main: HWND) -> Result<HWND> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let mut near = RECT::default();
    // SAFETY: `main` is the live main window; `near` is an out-parameter.
    let dpi = unsafe {
        let _ = GetWindowRect(main, &mut near);
        GetDpiForWindow(main).max(96) as i32
    };
    let (width, height) = (820 * dpi / 96, 600 * dpi / 96);
    let x = near.left + ((near.right - near.left) - width).max(0) / 2;
    let y = near.top + ((near.bottom - near.top) - height).max(0) / 2;
    // SAFETY: the class is registered; strings outlive the calls; every
    // child is created on a window this function just made.
    let (hwnd, controls) = unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("Find files"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let mut all = Vec::new();
        let mut child = |class: PCWSTR,
                         text: PCWSTR,
                         ex: WINDOW_EX_STYLE,
                         style: u32,
                         id: u16|
         -> Result<HWND> {
            let control = CreateWindowExW(
                ex,
                class,
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(hwnd),
                Some(HMENU(usize::from(id) as *mut _)),
                Some(instance.into()),
                None,
            )?;
            all.push(control);
            Ok(control)
        };
        let plain = WINDOW_EX_STYLE::default();
        let label = |text| (WC_STATICW, text, plain, SS_CENTERIMAGE, 0);
        let edit = |id| {
            (
                WC_EDITW,
                PCWSTR::null(),
                WS_EX_CLIENTEDGE,
                WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
                id,
            )
        };
        let check = |text, id| (WC_BUTTONW, text, plain, WS_TABSTOP.0 | BS_AUTOCHECKBOX, id);
        let button = |text, id, default: bool| {
            let kind = if default { BS_DEFPUSHBUTTON } else { 0 };
            (WC_BUTTONW, text, plain, WS_TABSTOP.0 | kind, id)
        };
        // Created in tab order; each label comes just before its field so
        // its Alt+letter moves there.
        let mut make = |spec: (PCWSTR, PCWSTR, WINDOW_EX_STYLE, u32, u16)| {
            child(spec.0, spec.1, spec.2, spec.3, spec.4)
        };
        let l_root = make(label(w!("Search &in:")))?;
        let root = make(edit(ID_ROOT))?;
        let subfolders = make(check(w!("&Subfolders"), ID_SUBFOLDERS))?;
        let l_names = make(label(w!("&Names:")))?;
        let names = make(edit(ID_NAMES))?;
        let l_text = make(label(w!("Containing &text:")))?;
        let text = make(edit(ID_TEXT))?;
        let case = make(check(w!("Match &case"), ID_CASE))?;
        let l_min = make(label(w!("Si&ze at least:")))?;
        let min = make(edit(ID_MIN))?;
        let l_max = make(label(w!("at &most:")))?;
        let max = make(edit(ID_MAX))?;
        let l_after = make(label(w!("Modified &after:")))?;
        let after = make(edit(ID_AFTER))?;
        let l_before = make(label(w!("&before:")))?;
        let before = make(edit(ID_BEFORE))?;
        let hint = make((
            WC_STATICW,
            w!("Sizes: 500, 10k, 2.5 MB\r\nTimes: 2026-01-31, or back from now: 12h, 7d, 2w, 1y"),
            plain,
            0x80,
            0,
        ))?;
        let start = make(button(w!("&Start"), ID_START, true))?;
        let stop = make(button(w!("Sto&p"), ID_STOP, false))?;
        let goto = make(button(w!("&Go to file"), ID_GOTO, false))?;
        let feed = make(button(w!("&Feed to panel"), ID_FEED, false))?;
        let close = make(button(w!("Close"), ID_CLOSE, false))?;
        let list = make((
            WC_LISTVIEWW,
            PCWSTR::null(),
            WS_EX_CLIENTEDGE,
            WS_TABSTOP.0 | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL,
            ID_LIST,
        ))?;
        let status = make((
            STATUS_CLASS,
            PCWSTR::null(),
            plain,
            SBARS_SIZEGRIP,
            ID_STATUS,
        ))?;
        drop(make);

        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(extended as usize)),
            Some(LPARAM(extended as isize)),
        );
        for (index, (title, width, right)) in COLUMNS.iter().enumerate() {
            let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
            let column = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: if *right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                cx: width * dpi / 96,
                pszText: windows::core::PWSTR(title.as_mut_ptr()),
                iSubItem: index as i32,
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(index)),
                Some(LPARAM((&raw const column) as isize)),
            );
        }
        let _ = SetWindowSubclass(list, Some(list_proc), 0, hwnd.0 as usize);
        SendMessageW(subfolders, BM_SETCHECK, Some(WPARAM(1)), None);
        let _ = EnableWindow(stop, false);
        (
            hwnd,
            Controls {
                root,
                subfolders,
                names,
                text,
                case,
                min,
                max,
                after,
                before,
                stop,
                list,
                status,
                all,
                labels: [
                    l_root, l_names, l_text, l_min, l_max, l_after, l_before, hint,
                ],
                buttons: [start, stop, goto, feed, close],
            },
        )
    };
    set_text(controls.names, "*");
    let finder = Box::new(Finder {
        hwnd,
        main,
        palette: Cell::new(palette),
        separator: separator.to_owned(),
        controls,
        font: Cell::new(HFONT::default()),
        hits: RefCell::new(Vec::new()),
        search: RefCell::new(None),
        searched: RefCell::default(),
        complete: Cell::new(false),
        last_focus: Cell::new(None),
    });
    // SAFETY: the pointer stays valid until WM_NCDESTROY takes it back.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(finder) as isize) };
    OPEN.set(Some(hwnd));
    if let Some(finder) = finder_of(hwnd) {
        finder.update_font();
        finder.set_status("Fill in what to look for, then press Enter.");
    }
    // SAFETY: shows the new window of this thread.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNORMAL) };
    Ok(hwnd)
}

fn finder_of<'a>(hwnd: HWND) -> Option<&'a Finder> {
    // SAFETY: zero, or the pointer stored by `create`, valid until
    // WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Finder).as_ref() }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: takes back the box stored by `create`; nothing else refers
        // to it once the userdata is cleared. Dropping it stops the search.
        unsafe {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Finder;
            if !ptr.is_null() {
                let finder = Box::from_raw(ptr);
                let _ = DeleteObject(HGDIOBJ(finder.font.get().0));
            }
        }
        OPEN.set(None);
    }
    let handled = finder_of(hwnd).and_then(|finder| finder.handle(msg, wparam, lparam));
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// F3 and F4 in the results list.
extern "system" fn list_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    owner: usize,
) -> LRESULT {
    if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
        // SAFETY: reads the keyboard state of the current message.
        let held = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
        let plain = !held(VK_CONTROL.0) && !held(VK_SHIFT.0) && !held(VK_MENU.0);
        let key = wparam.0 as u16;
        if plain
            && (key == VK_F3.0 || key == VK_F4.0)
            && let Some(finder) = finder_of(HWND(owner as *mut _))
        {
            if key == VK_F3.0 {
                finder.view_selected();
            } else {
                finder.post_selected(WM_APP_EDIT);
            }
            return LRESULT(0);
        }
    }
    // SAFETY: forwards to the list's own procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn set_text(hwnd: HWND, text: &str) {
    // SAFETY: sets the text of a live window; the string outlives the call.
    let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
}

fn get_text(hwnd: HWND) -> String {
    // SAFETY: reads the text of a live window into a buffer of its length.
    unsafe {
        let len = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buffer = vec![0u16; len + 1];
        let copied = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
        String::from_utf16_lossy(&buffer[..copied])
    }
}

fn checked(hwnd: HWND) -> bool {
    // SAFETY: asks a live check box for its state.
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None) }.0 == 1
}

/// Local midnight at the start of a calendar day, as a system time.
fn local_midnight(year: i32, month: u32, day: u32) -> Option<SystemTime> {
    let local = SYSTEMTIME {
        wYear: u16::try_from(year).ok()?,
        wMonth: month as u16,
        wDay: day as u16,
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    let mut filetime = FILETIME::default();
    // SAFETY: all pointers refer to live locals of the right types.
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut filetime).ok()?;
    }
    filetime_to_system(filetime)
}

impl Finder {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => {
                self.layout();
                Some(LRESULT(0))
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                match id {
                    ID_START if self.list_has_focus() && self.selected().is_some() => {
                        self.post_selected(WM_APP_GOTO);
                    }
                    ID_START => self.start(),
                    ID_STOP => self.stop(),
                    ID_GOTO => self.post_selected(WM_APP_GOTO),
                    ID_FEED => self.feed(),
                    ID_CLOSE if self.search.borrow().is_some() => self.stop(),
                    ID_CLOSE => {
                        // SAFETY: destroys this thread's window.
                        let _ = unsafe { DestroyWindow(self.hwnd) };
                    }
                    _ => return None,
                }
                Some(LRESULT(0))
            }
            // Like a dialog: the focus comes back to the control that had it,
            // for example the results list after a viewer closes.
            WM_ACTIVATE => {
                // SAFETY: focus calls on this thread's windows.
                unsafe {
                    if wparam.0 & 0xFFFF == 0 {
                        let focus = GetFocus();
                        if IsChild(self.hwnd, focus).as_bool() {
                            self.last_focus.set(Some(focus));
                        }
                    } else {
                        let target = self.last_focus.get().unwrap_or(self.controls.names);
                        let _ = SetFocus(Some(target));
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // SAFETY: destroys this thread's window.
                let _ = unsafe { DestroyWindow(self.hwnd) };
                Some(LRESULT(0))
            }
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                if header.hwndFrom != self.controls.list {
                    return None;
                }
                match header.code {
                    LVN_GETDISPINFOW => {
                        // SAFETY: for LVN_GETDISPINFOW lParam is an
                        // NMLVDISPINFOW that the list owns for this call.
                        let info = unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) };
                        self.fill(info);
                        Some(LRESULT(0))
                    }
                    NM_DBLCLK => {
                        self.post_selected(WM_APP_GOTO);
                        Some(LRESULT(0))
                    }
                    _ => None,
                }
            }
            WM_APP_SEARCH => {
                self.drain();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == PROGRESS_TIMER => {
                self.show_progress();
                Some(LRESULT(0))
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
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn dpi(&self) -> i32 {
        // SAFETY: reads the DPI of this live window.
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32
    }

    fn scale(&self, value: i32) -> i32 {
        value * self.dpi() / 96
    }

    fn update_font(&self) {
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: `metrics` is a correctly sized out-parameter; the font is
        // owned here and deleted when replaced or when the window goes.
        unsafe {
            let _ = SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&raw mut metrics).cast()),
                0,
                self.dpi() as u32,
            );
            let font = CreateFontIndirectW(&metrics.lfMessageFont);
            for &control in &self.controls.all {
                SendMessageW(
                    control,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
            let old = self.font.replace(font);
            if !old.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
        }
        self.layout();
    }

    fn layout(&self) {
        let c = &self.controls;
        let mut client = RECT::default();
        let mut bar = RECT::default();
        // SAFETY: out-parameters for live windows; the status bar sizes
        // itself on WM_SIZE.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
            SendMessageW(c.status, WM_SIZE, None, None);
            let _ = GetWindowRect(c.status, &mut bar);
        }
        let s = |v| self.scale(v);
        let margin = s(10);
        let row = s(24);
        let gap = s(6);
        let label = s(118);
        let check = s(110);
        let right = client.right - margin;
        let field = label + margin;
        let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            // SAFETY: moves a live child of this window.
            let _ = unsafe { MoveWindow(hwnd, x, y, w.max(0), h, true) };
        };
        let mut y = margin;
        let wide = right - check - gap - field;
        let [
            l_root,
            l_names,
            l_text,
            l_min,
            l_max,
            l_after,
            l_before,
            hint,
        ] = c.labels;
        place(l_root, margin, y, label, row);
        place(c.root, field, y, wide, row);
        place(c.subfolders, right - check, y, check, row);
        y += row + gap;
        place(l_names, margin, y, label, row);
        place(c.names, field, y, wide, row);
        y += row + gap;
        place(l_text, margin, y, label, row);
        place(c.text, field, y, wide, row);
        place(c.case, right - check, y, check, row);
        y += row + gap;
        let short = s(100);
        let small_label = s(70);
        place(l_min, margin, y, label, row);
        place(c.min, field, y, short, row);
        place(l_max, field + short + gap, y, small_label, row);
        place(c.max, field + short + gap + small_label, y, short, row);
        let hint_x = field + 2 * short + 2 * gap + small_label + s(12);
        place(hint, hint_x, y + s(3), right - hint_x, 2 * row + gap);
        y += row + gap;
        place(l_after, margin, y, label, row);
        place(c.after, field, y, short, row);
        place(l_before, field + short + gap, y, small_label, row);
        place(c.before, field + short + gap + small_label, y, short, row);
        y += row + gap + s(4);
        let button = s(104);
        for (i, &b) in c.buttons.iter().enumerate() {
            let x = field + i as i32 * (button + gap);
            place(b, x, y, button, s(28));
        }
        y += s(28) + gap + s(2);
        let bottom = client.bottom - (bar.bottom - bar.top);
        place(c.list, margin, y, right - margin, bottom - y - gap);
    }

    fn set_status(&self, text: &str) {
        let text = HSTRING::from(text);
        // SAFETY: the status bar copies the text during the call.
        unsafe {
            SendMessageW(
                self.controls.status,
                SB_SETTEXTW,
                Some(WPARAM(0)),
                Some(LPARAM(text.as_ptr() as isize)),
            );
        }
    }

    fn warn(&self, field: HWND, message: &str) {
        // SAFETY: a modal message box owned by this window; then the field
        // with the problem gets the focus.
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(message),
                w!("Find files"),
                MB_OK | MB_ICONWARNING,
            );
            let _ = SetFocus(Some(field));
            SendMessageW(field, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    /// Reads the fields into a query, or tells the user what is wrong.
    fn query(&self) -> Option<Query> {
        let c = &self.controls;
        let roots: Vec<PathBuf> = get_text(c.root)
            .split(';')
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(PathBuf::from)
            .collect();
        if roots.is_empty() {
            self.warn(c.root, "Type the folder to search in.");
            return None;
        }
        if let Some(missing) = roots.iter().find(|r| !r.is_absolute() || !r.is_dir()) {
            self.warn(
                c.root,
                &format!("This folder was not found:\n{}", missing.display()),
            );
            return None;
        }
        let size = |field: HWND| match search::parse_size(&get_text(field)) {
            Ok(size) => Some(size),
            Err(message) => {
                self.warn(field, &message);
                None
            }
        };
        let min_size = size(c.min)?;
        let max_size = size(c.max)?;
        let now = SystemTime::now();
        let time = |field: HWND| -> Option<Option<SystemTime>> {
            match search::parse_when(&get_text(field)) {
                Ok(None) => Some(None),
                Ok(Some(When::Ago(span))) => Some(Some(
                    now.checked_sub(span).unwrap_or(SystemTime::UNIX_EPOCH),
                )),
                Ok(Some(When::Date { year, month, day })) => match local_midnight(year, month, day)
                {
                    Some(at) => Some(Some(at)),
                    None => {
                        self.warn(field, "That date cannot be used.");
                        None
                    }
                },
                Err(message) => {
                    self.warn(field, &message);
                    None
                }
            }
        };
        let modified_after = time(c.after)?;
        let modified_before = time(c.before)?;
        Some(Query {
            roots,
            names: search::name_mask(&get_text(c.names)),
            subfolders: checked(c.subfolders),
            text: TextQuery::new(&get_text(c.text), checked(c.case)),
            min_size,
            max_size,
            modified_after,
            modified_before,
        })
    }

    fn start(&self) {
        let Some(query) = self.query() else {
            return;
        };
        // The previous search, if any, stops when dropped.
        self.search.borrow_mut().take();
        self.hits.borrow_mut().clear();
        self.set_count(false);
        let mut label = get_text(self.controls.names).trim().to_owned();
        if label.is_empty() {
            label.push('*');
        }
        if let Some(text) = &query.text {
            label.push_str(&format!(" containing \u{201C}{}\u{201D}", text.text()));
        }
        *self.searched.borrow_mut() = (query.roots.clone(), label);
        self.complete.set(false);
        let target = self.hwnd.0 as usize;
        let search = Search::start(
            query,
            Arc::new(FindFileEnumerator),
            Arc::new(move || {
                // SAFETY: posts to the find window; a closed window makes
                // this fail harmlessly.
                let _ = unsafe {
                    PostMessageW(
                        Some(HWND(target as *mut _)),
                        WM_APP_SEARCH,
                        WPARAM(0),
                        LPARAM(0),
                    )
                };
            }),
        );
        *self.search.borrow_mut() = Some(search);
        // SAFETY: plain calls on live windows of this thread.
        unsafe {
            let _ = EnableWindow(self.controls.stop, true);
            let _ = SetTimer(Some(self.hwnd), PROGRESS_TIMER, 200, None);
            let _ = SetFocus(Some(self.controls.list));
        }
        self.set_status("Searching...");
    }

    fn stop(&self) {
        if let Some(search) = self.search.borrow().as_ref() {
            search.cancel();
        }
    }

    fn show_progress(&self) {
        let progress = match self.search.borrow().as_ref() {
            Some(search) => search.progress(),
            None => return,
        };
        let sep = &self.separator;
        self.set_status(&format!(
            "Searching: {} found, {} folders, {} files. {}",
            text::group_digits(progress.found as u64, sep),
            text::group_digits(progress.folders, sep),
            text::group_digits(progress.files, sep),
            progress.current.display(),
        ));
    }

    fn drain(&self) {
        let drained = match self.search.borrow().as_ref() {
            Some(search) => search.drain(),
            None => return,
        };
        if !drained.hits.is_empty() {
            let first = self.hits.borrow().is_empty();
            self.hits.borrow_mut().extend(drained.hits);
            self.set_count(true);
            if first {
                self.select(0);
            }
        }
        if let Some(summary) = drained.done {
            self.search.borrow_mut().take();
            // SAFETY: plain calls on live windows of this thread.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), PROGRESS_TIMER);
                if GetFocus() == self.controls.stop {
                    let _ = SetFocus(Some(self.controls.list));
                }
                let _ = EnableWindow(self.controls.stop, false);
            }
            self.complete
                .set(!summary.cancelled && summary.unreadable == 0);
            self.set_status(&self.summary_text(&summary));
        }
    }

    fn summary_text(&self, summary: &Summary) -> String {
        let sep = &self.separator;
        let mut text = format!(
            "{} found in {} folders and {} files ({:.1} s)",
            text::group_digits(summary.found as u64, sep),
            text::group_digits(summary.folders, sep),
            text::group_digits(summary.files, sep),
            summary.elapsed.as_secs_f64(),
        );
        if summary.cancelled {
            text.push_str(". Stopped");
        }
        if summary.unreadable > 0 {
            text.push_str(&format!(
                ". {} could not be read",
                text::group_digits(summary.unreadable, sep)
            ));
            if let Some(error) = &summary.first_error {
                text.push_str(&format!(", e.g. {error}"));
            }
        }
        if summary.found > 0 {
            text.push_str(". Enter goes to the file, F3 views, F4 edits");
        }
        text.push('.');
        text
    }

    fn set_count(&self, keep: bool) {
        let count = self.hits.borrow().len();
        let flags = if keep {
            LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL
        } else {
            LVSICF_NOSCROLL
        };
        // SAFETY: tells the owner-data list how many rows it has.
        unsafe {
            SendMessageW(
                self.controls.list,
                LVM_SETITEMCOUNT,
                Some(WPARAM(count)),
                Some(LPARAM(flags as isize)),
            );
        }
    }

    fn select(&self, row: usize) {
        let state = windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(
            LVIS_SELECTED.0 | LVIS_FOCUSED.0,
        );
        let item = LVITEMW {
            state,
            stateMask: state,
            ..Default::default()
        };
        // SAFETY: the item outlives the synchronous sends.
        unsafe {
            SendMessageW(
                self.controls.list,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM((&raw const item) as isize)),
            );
            SendMessageW(
                self.controls.list,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(row)),
                Some(LPARAM(0)),
            );
        }
    }

    fn list_has_focus(&self) -> bool {
        // SAFETY: reads this thread's focus window.
        unsafe { GetFocus() == self.controls.list }
    }

    fn selected(&self) -> Option<PathBuf> {
        // SAFETY: asks a live list for its selected row.
        let row = unsafe {
            SendMessageW(
                self.controls.list,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
        };
        let row = usize::try_from(row.0).ok()?;
        self.hits.borrow().get(row).map(Hit::path)
    }

    fn view_selected(&self) {
        let Some(path) = self.selected() else {
            return;
        };
        if path.is_dir() {
            return;
        }
        if let Err(message) = viewer::open(&path, self.palette.get(), self.hwnd) {
            // SAFETY: a modal message box owned by this window.
            unsafe {
                MessageBoxW(
                    Some(self.hwnd),
                    &HSTRING::from(message),
                    w!("Find files"),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }

    /// Shows everything found so far in the active panel.
    fn feed(&self) {
        if self.hits.borrow().is_empty() {
            self.set_status("There are no results to show in a panel.");
            return;
        }
        let (searched, label) = self.searched.borrow().clone();
        let paths: Vec<PathBuf> = self.hits.borrow().iter().map(Hit::path).collect();
        match Found::new(&searched, paths, label, !self.complete.get()) {
            Some(found) => self.post(WM_APP_FEED, found),
            None => self.warn(
                self.controls.root,
                "One panel cannot show files from different drives. Search one drive at a time.",
            ),
        }
    }

    /// Hands the selected path to the main window.
    fn post_selected(&self, message: u32) {
        let Some(path) = self.selected() else {
            return;
        };
        if message == WM_APP_EDIT && path.is_dir() {
            return;
        }
        self.post(message, path);
    }

    /// Posts `payload` to the main window, in a box.
    fn post<T>(&self, message: u32, payload: T) {
        let boxed = Box::into_raw(Box::new(payload));
        // SAFETY: on success the main window takes ownership of the box; on
        // failure it is reclaimed here.
        unsafe {
            if PostMessageW(Some(self.main), message, WPARAM(0), LPARAM(boxed as isize)).is_err() {
                drop(Box::from_raw(boxed));
            }
        }
    }

    fn fill(&self, info: &mut NMLVDISPINFOW) {
        let item = &mut info.item;
        if (item.mask & LVIF_TEXT).0 == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let hits = self.hits.borrow();
        let Some(hit) = usize::try_from(item.iItem)
            .ok()
            .and_then(|row| hits.get(row))
        else {
            return;
        };
        let entry = &hit.entry;
        let text = match item.iSubItem {
            0 => entry.name().to_string_lossy().into_owned(),
            1 => hit.folder.display().to_string(),
            2 if entry.is_dir() => "<DIR>".to_owned(),
            2 => text::group_digits(entry.size(), &self.separator),
            3 => entry.modified().map(format::date_time).unwrap_or_default(),
            _ => String::new(),
        };
        let capacity = item.cchTextMax as usize - 1;
        let mut written = 0;
        for (i, unit) in text.encode_utf16().take(capacity).enumerate() {
            // SAFETY: the list provides a buffer of `cchTextMax` units.
            unsafe { *item.pszText.0.add(i) = unit };
            written = i + 1;
        }
        // SAFETY: `written` < `cchTextMax`, inside the buffer.
        unsafe { *item.pszText.0.add(written) = 0 };
    }
}
