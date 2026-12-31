//! Ctrl+Shift+S synchronize folders, arranged as in Total Commander: the two
//! folders, what to compare and what to show, and a list of the items on both
//! sides with a sign for the proposed action between them. The comparison runs in
//! `ferrum_core::sync` on a worker thread that posts `WM_APP_SCAN` here.
//!
//! The proposals can be changed for the selected rows, with the buttons
//! below the list or its menu, and by a click on the sign. Nothing is written
//! until the user confirms the whole plan, which `transfer` then carries
//! out; afterwards the folders are compared again, so what is left shows.
//!
//! Each complete comparison of folders that were synchronized before, or
//! just now, renews what is remembered of them (`ferrum_core::sync::sync_memory`).
//!
//! An archive, or a folder in one, can take the place of a folder. Then the
//! window only shows what differs, and nothing can be chosen or run.
//!
//! Keys are those of a dialog (see `find`): Enter compares. Esc stops a
//! running comparison, otherwise closes. In the list F3 views the left file
//! (the right one, if there is no other), and Shift+F3 the right one. Del
//! deletes the selected items, once confirmed, and Ctrl+A selects all.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrum_core::archive::{self, Archives};
use ferrum_core::panel::mask::Mask;
use ferrum_core::remote::device::{self, Shown as _};
use ferrum_core::settings::CopySettings;
use ferrum_core::sync::sync_memory::{Keeper, Memory};
use ferrum_core::sync::sync_plan::Copied;
use ferrum_core::sync::{Action, Mode, Query, Rows, Scan, Shown, Summary, Wish};
use ferrum_core::text;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, HBRUSH, HFONT, HGDIOBJ, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_POSTPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW,
    CDRF_NOTIFYPOSTPAINT, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_CENTER,
    LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVM_SETITEMSTATE,
    LVN_GETDISPINFOW, LVNI_FOCUSED, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS, LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL,
    NM_CLICK, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR, NMITEMACTIVATE, NMLVCUSTOMDRAW, NMLVDISPINFOW,
    WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTVIEWW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_A, VK_CONTROL, VK_DELETE,
    VK_F3, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_RESETCONTENT, CB_SETCURSEL, CB_SETEDITSEL, CBN_SELCHANGE,
    CBS_AUTOHSCROLL, CBS_DROPDOWN, CBS_DROPDOWNLIST, CS_DBLCLKS, CreateWindowExW, DefWindowProcW,
    DestroyWindow, ES_AUTOHSCROLL, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, GetWindowRect,
    HMENU, IDC_ARROW, IsChild, IsDialogMessageW, IsIconic, KillTimer, LoadCursorW, MB_ICONWARNING,
    MSG, MoveWindow, NONCLIENTMETRICSW, PostMessageW, RegisterClassExW, SPI_GETNONCLIENTMETRICS,
    SW_RESTORE, SW_SHOWMAXIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetForegroundWindow,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DPICHANGED, WM_KEYDOWN,
    WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result, w};

use crate::files::fidelity;
use crate::remote::containers;
use crate::remote::ssh;
use crate::ui::accessible;
use crate::ui::dialogs::Weight;
use crate::ui::dialogs::{self, MenuItem};
use crate::ui::file_dialog;
use crate::ui::format;
use crate::ui::skin;
use crate::view::viewer;
use crate::window::find::{checked, get_text, set_text};
use crate::window::transfer::{self, SYNC_DONE, SYNC_NOT_RUN};

/// To the main window: lParam is a `Box<Vec<String>>`, the masks typed.
pub const WM_APP_SYNC_MASKS: u32 = WM_APP + 74;
/// From the scan: rows or the end are waiting.
const WM_APP_SCAN: u32 = WM_APP + 70;
/// What the folders have in common could not be written down.
const WM_APP_FORGOTTEN: u32 = WM_APP + 72;
/// The file to view has been unpacked, or not.
const WM_APP_UNPACKED: u32 = WM_APP + 73;

const CLASS: PCWSTR = w!("FerrumSync");
const TITLE: PCWSTR = w!("Synchronize folders");
const STATUS_CLASS: PCWSTR = w!("msctls_statusbar32");
const SB_SETTEXTW: u32 = 0x040B;
const SBARS_SIZEGRIP: u32 = 0x0100;
const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_PUSHLIKE: u32 = 0x1000;
const SS_CENTERIMAGE: u32 = 0x0200;
const PROGRESS_TIMER: usize = 1;

const ID_COMPARE: u16 = 1;
const ID_CLOSE: u16 = 2;
const ID_LEFT: u16 = 101;
const ID_RIGHT: u16 = 102;
const ID_MASK: u16 = 103;
const ID_SUBFOLDERS: u16 = 104;
const ID_CONTENTS: u16 = 105;
const ID_MODE: u16 = 106;
const ID_EQUAL: u16 = 107;
const ID_ASYMMETRIC: u16 = 108;
const ID_ONLY_MARKED: u16 = 109;
const ID_EMPTY: u16 = 110;
const ID_IGNORE_DATE: u16 = 111;
const ID_SHOW_RIGHT: u16 = 112;
const ID_DIFFERENT: u16 = 113;
const ID_SHOW_LEFT: u16 = 114;
const ID_PAIRS: u16 = 115;
const ID_SINGLES: u16 = 116;
const ID_BROWSE: [u16; 2] = [117, 118];
const ID_STOP: u16 = 120;
const ID_SYNC: u16 = 121;
const ID_TO_RIGHT: u16 = 122;
const ID_TO_LEFT: u16 = 123;
const ID_DELETE: u16 = 124;
const ID_SKIP: u16 = 125;
const ID_PROPOSED: u16 = 126;
const ID_LIST: u16 = 130;
const ID_STATUS: u16 = 131;

const COLUMNS: [(&str, i32, i32); 8] = [
    ("Name", 280, 0),
    ("Size", 95, 1),
    ("Date", 125, 0),
    ("\u{21D4}", 44, 2),
    ("Date", 125, 0),
    ("Size", 95, 1),
    ("Name", 280, 0),
    ("What is done, and why", 300, 0),
];
/// The one with the sign.
const SIGN: i32 = 3;

/// The sign for an action, and the color of its row. Without a color it is
/// that of the list.
fn sign(action: Action) -> (&'static str, Option<COLORREF>) {
    let colors = skin::colors();
    let (sign, color) = match action {
        Action::Nothing => ("=", None),
        Action::Copy(1) => ("\u{2192}", Some(colors.to_right)),
        Action::Copy(_) => ("\u{2190}", Some(colors.to_left)),
        Action::Conflict => ("\u{2260}", Some(colors.problem)),
        Action::Delete(_) => ("\u{2715}", Some(colors.deleted)),
        Action::Skip => ("\u{2013}", Some(colors.skipped)),
    };
    (sign, color.map(crate::app::panel_view::Palette::from_rgb))
}

thread_local! {
    /// The one window, if open.
    static OPEN: Cell<Option<HWND>> = const { Cell::new(None) };
}

struct Controls {
    roots: [HWND; 2],
    mask: HWND,
    subfolders: HWND,
    contents: HWND,
    mode: HWND,
    asymmetric: HWND,
    only_marked: HWND,
    empty: HWND,
    ignore_date: HWND,
    browse: [HWND; 2],
    /// Right, equal, different, left, pairs, singles.
    shown: [HWND; 6],
    /// Compare, Synchronize, Stop, Close.
    buttons: [HWND; 4],
    /// What to do with the selected rows.
    wishes: [HWND; 5],
    list: HWND,
    status: HWND,
    /// Direction, show, selected rows.
    labels: [HWND; 3],
    /// Every child, for fonts.
    all: Vec<HWND>,
}

/// Tells folders apart for what is remembered of them.
fn place(folder: &Path) -> String {
    if !device::abilities(folder).far {
        return fidelity::place(folder);
    }
    // For root they are the same files.
    let folder = device::as_root(folder, false);
    let (name, server) = match device::is_container(&folder) {
        true => containers::parts(&folder),
        false => (String::new(), device::name_of(&folder)),
    };
    let address = server.map(|name| ssh::address(&name)).unwrap_or_default();
    let id = match name.is_empty() {
        true => String::new(),
        false => containers::id_of(&folder).unwrap_or_default(),
    };
    format!("{address} {id} {}", folder.to_string_lossy())
}

/// A file of an archive or a server on its way to the viewer.
struct Unpacking {
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    content: Arc<Mutex<Option<std::io::Result<viewer::Subject>>>>,
}

impl Drop for Unpacking {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct SyncWindow {
    hwnd: HWND,
    main: HWND,
    separator: String,
    tolerance: Cell<Duration>,
    /// What is being copied, or was; for the comparison after it.
    copied: RefCell<Copied>,
    /// The names marked in the panels when the window was opened.
    marked: RefCell<HashSet<String>>,
    masks: RefCell<Vec<String>>,
    controls: Controls,
    font: Cell<HFONT>,
    rows: RefCell<Rows>,
    scan: RefCell<Option<Scan>>,
    /// The folders the rows are about.
    compared: RefCell<[PathBuf; 2]>,
    /// What was compared last, to do it again.
    query: RefCell<Option<Query>>,
    /// The rows are all there: the scan came to its end.
    complete: Cell<bool>,
    /// The plan is being carried out.
    busy: Cell<bool>,
    /// These folders were synchronized, and not completely compared since.
    ran: Cell<bool>,
    /// Where what they have in common is remembered.
    memory: PathBuf,
    archives: Arc<Archives>,
    unpacking: RefCell<Option<Unpacking>>,
    /// What to say about the last comparison, besides the totals.
    ended: RefCell<String>,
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
        hIcon: crate::app::chrome::app_icon(),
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

/// What the main window knows for this one.
pub struct Start<'a> {
    pub folders: [PathBuf; 2],
    /// Names of items in either folder.
    pub marked: HashSet<String>,
    pub tolerance: Duration,
    pub separator: &'a str,
    /// Masks typed before.
    pub masks: Vec<String>,
    pub memory: PathBuf,
    pub archives: Arc<Archives>,
}

/// Opens the window, or brings back the open one. The panels' folders fill
/// the fields unless there is a comparison to look at.
pub fn open(start: Start, main: HWND) {
    let (folders, marked) = (start.folders.clone(), start.marked.clone());
    let tolerance = start.tolerance;
    let hwnd = match OPEN.get() {
        Some(hwnd) => hwnd,
        None => match create(start, main) {
            Ok(hwnd) => hwnd,
            Err(_) => return,
        },
    };
    let Some(window) = window_of(hwnd) else {
        return;
    };
    window.tolerance.set(tolerance);
    let unused =
        window.scan.borrow().is_none() && *window.compared.borrow() == <[PathBuf; 2]>::default();
    if unused {
        for (field, folder) in window.controls.roots.iter().zip(&folders) {
            set_text(*field, &folder.shown());
        }
    }
    if window.typed_roots() == folders {
        window.marked.replace(marked);
        window.update_buttons();
    }
    // SAFETY: shows, raises and focuses this thread's live window.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        if unused {
            let _ = SetFocus(Some(window.controls.buttons[0]));
        }
    }
}

/// Gives the window its dialog keys; see `find::translate`.
pub fn translate(msg: &MSG) -> bool {
    let Some(hwnd) = OPEN.get() else {
        return false;
    };
    // SAFETY: `msg` came from GetMessageW; `hwnd` is a live window of this
    // thread. Only messages for it or its children are taken.
    unsafe { IsDialogMessageW(hwnd, msg).as_bool() }
}

/// Closes the window; called when the main window goes away.
pub fn close() {
    if let Some(hwnd) = OPEN.get() {
        // SAFETY: destroys this thread's window; WM_NCDESTROY frees it.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

fn create(start: Start, main: HWND) -> Result<HWND> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let mut near = RECT::default();
    // SAFETY: `main` is the live main window; `near` is an out-parameter.
    let dpi = unsafe {
        let _ = GetWindowRect(main, &mut near);
        GetDpiForWindow(main).max(96) as i32
    };
    let (width, height) = (1140 * dpi / 96, 700 * dpi / 96);
    let x = near.left + ((near.right - near.left) - width).max(0) / 2;
    let y = near.top + ((near.bottom - near.top) - height).max(0) / 2;
    // SAFETY: the class is registered; strings outlive the calls; every
    // child is created on a window this function just made.
    let (hwnd, controls) = unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            TITLE,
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
        let mut make = |class: PCWSTR, text: PCWSTR, style: u32, id: u16| -> Result<HWND> {
            let edge = if matches!(id, ID_LEFT | ID_RIGHT | ID_LIST) {
                WS_EX_CLIENTEDGE
            } else {
                WINDOW_EX_STYLE::default()
            };
            let control = CreateWindowExW(
                edge,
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
        let tab = WS_TABSTOP.0;
        let edit = tab | ES_AUTOHSCROLL as u32;
        let check = tab | BS_AUTOCHECKBOX;
        let toggle = check | BS_PUSHLIKE;
        let null = PCWSTR::null();
        let button = WC_BUTTONW;
        // Created in tab order; each label comes just before its field so
        // its Alt+letter moves there.
        let left = make(WC_EDITW, null, edit, ID_LEFT)?;
        let browse_left = make(button, w!(">>"), tab, ID_BROWSE[0])?;
        let drop = tab | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32;
        let mask = make(WC_COMBOBOXW, null, drop, ID_MASK)?;
        let right = make(WC_EDITW, null, edit, ID_RIGHT)?;
        let browse_right = make(button, w!(">>"), tab, ID_BROWSE[1])?;
        let compare = make(button, w!("&Compare"), tab | BS_DEFPUSHBUTTON, ID_COMPARE)?;
        let only_marked = make(
            button,
            w!("On&ly selected (in main window)"),
            check,
            ID_ONLY_MARKED,
        )?;
        let empty = make(button, w!("Empt&y directories"), check, ID_EMPTY)?;
        let asymmetric = make(button, w!("&Asymmetric"), check, ID_ASYMMETRIC)?;
        let subfolders = make(button, w!("S&ubdirs"), check, ID_SUBFOLDERS)?;
        let contents = make(button, w!("&by content"), check, ID_CONTENTS)?;
        let ignore_date = make(button, w!("&ignore date"), check, ID_IGNORE_DATE)?;
        let l_show = make(WC_STATICW, w!("Show:"), SS_CENTERIMAGE, 0)?;
        let shown = [
            make(button, null, toggle, ID_SHOW_RIGHT)?,
            make(button, null, toggle, ID_EQUAL)?,
            make(button, null, toggle, ID_DIFFERENT)?,
            make(button, null, toggle, ID_SHOW_LEFT)?,
            make(button, w!("duplicates"), toggle, ID_PAIRS)?,
            make(button, w!("singles"), toggle, ID_SINGLES)?,
        ];
        let sync = make(button, w!("&Synchronize..."), tab, ID_SYNC)?;
        let stop = make(button, w!("Sto&p"), tab, ID_STOP)?;
        let close = make(button, w!("Close"), tab, ID_CLOSE)?;
        let report = LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS;
        let list = make(WC_LISTVIEWW, null, tab | report, ID_LIST)?;
        let l_rows = make(WC_STATICW, w!("Selected rows:"), SS_CENTERIMAGE, 0)?;
        let wishes = [
            make(button, w!("Copy ri&ght"), tab, ID_TO_RIGHT)?,
            make(button, w!("Copy l&eft"), tab, ID_TO_LEFT)?,
            make(button, w!("Dele&te"), tab, ID_DELETE)?,
            make(button, w!("S&kip"), tab, ID_SKIP)?,
            make(button, w!("As pr&oposed"), tab, ID_PROPOSED)?,
        ];
        let l_mode = make(WC_STATICW, w!("&Direction:"), SS_CENTERIMAGE, 0)?;
        let list_style = tab | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0;
        let mode = make(WC_COMBOBOXW, null, list_style, ID_MODE)?;
        for (control, name) in [
            (left, "Left folder"),
            (browse_left, "Choose the left folder"),
            (mask, "Files"),
            (right, "Right folder"),
            (browse_right, "Choose the right folder"),
            (shown[0], "Show what is copied to the right"),
            (shown[1], "Show equal files"),
            (shown[2], "Show different files"),
            (shown[3], "Show what is copied to the left"),
            (shown[4], "Show what is on both sides"),
            (shown[5], "Show what is on one side"),
            (list, "Differences"),
        ] {
            accessible::name(control, name);
        }
        let status = make(STATUS_CLASS, PCWSTR::null(), SBARS_SIZEGRIP, ID_STATUS)?;

        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(extended as usize)),
            Some(LPARAM(extended as isize)),
        );
        for (index, (title, width, align)) in COLUMNS.iter().enumerate() {
            let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
            let column = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: [LVCFMT_LEFT, LVCFMT_RIGHT, LVCFMT_CENTER][*align as usize],
                cx: width * dpi / 96,
                pszText: PWSTR(title.as_mut_ptr()),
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
        for choice in Mode::ALL {
            let label = HSTRING::from(choice.label());
            let label = LPARAM(label.as_ptr() as isize);
            SendMessageW(mode, CB_ADDSTRING, None, Some(label));
        }
        SendMessageW(mode, CB_SETCURSEL, Some(WPARAM(0)), None);
        let _ = SetWindowSubclass(list, Some(list_proc), 0, hwnd.0 as usize);
        for &on in [subfolders, empty].iter().chain(&shown) {
            SendMessageW(on, BM_SETCHECK, Some(WPARAM(1)), None);
        }
        set_text(mask, "*");
        for &button in [sync, stop].iter().chain(&wishes) {
            let _ = EnableWindow(button, false);
        }
        (
            hwnd,
            Controls {
                roots: [left, right],
                mask,
                subfolders,
                contents,
                mode,
                asymmetric,
                only_marked,
                empty,
                ignore_date,
                browse: [browse_left, browse_right],
                shown,
                buttons: [compare, sync, stop, close],
                wishes,
                list,
                status,
                labels: [l_mode, l_show, l_rows],
                all,
            },
        )
    };
    let window = Box::new(SyncWindow {
        hwnd,
        main,
        separator: start.separator.to_owned(),
        tolerance: Cell::default(),
        copied: RefCell::default(),
        marked: RefCell::default(),
        masks: RefCell::new(start.masks),
        controls,
        font: Cell::default(),
        rows: RefCell::default(),
        scan: RefCell::default(),
        compared: RefCell::default(),
        query: RefCell::default(),
        complete: Cell::default(),
        busy: Cell::default(),
        ran: Cell::default(),
        memory: start.memory,
        archives: start.archives,
        unpacking: RefCell::default(),
        ended: RefCell::default(),
        last_focus: Cell::default(),
    });
    // SAFETY: the pointer stays valid until WM_NCDESTROY takes it back.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(window) as isize) };
    OPEN.set(Some(hwnd));
    if let Some(window) = window_of(hwnd) {
        window.update_font();
        window.fill_masks();
        window
            .set_status("Press Enter to compare. No file is changed until you have confirmed it.");
    }
    skin::dress(hwnd);
    // SAFETY: shows the new window of this thread.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWMAXIMIZED) };
    if let Some(window) = window_of(hwnd) {
        dialogs::fill_width(window.controls.list, COLUMNS.len(), &[0, 6, 7]);
    }
    Ok(hwnd)
}

fn window_of<'a>(hwnd: HWND) -> Option<&'a SyncWindow> {
    // SAFETY: zero, or the pointer stored by `create`, valid until
    // WM_NCDESTROY clears it.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SyncWindow).as_ref() }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: takes back the box stored by `create`; nothing else refers
        // to it once the userdata is cleared. Dropping it stops the scan.
        unsafe {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut SyncWindow;
            if !ptr.is_null() {
                let window = Box::from_raw(ptr);
                let _ = DeleteObject(HGDIOBJ(window.font.get().0));
            }
        }
        OPEN.set(None);
    }
    let handled = window_of(hwnd).and_then(|window| window.handle(msg, wparam, lparam));
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// The keys of the list.
extern "system" fn list_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    owner: usize,
) -> LRESULT {
    if msg == WM_KEYDOWN
        && let Some(window) = window_of(HWND(owner as *mut _))
    {
        // SAFETY: reads the keyboard state of the current message.
        let held = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
        let (control, shift) = (held(VK_CONTROL.0), held(VK_SHIFT.0));
        let key = wparam.0 as u16;
        let known = !held(VK_MENU.0)
            && match (control, shift) {
                (false, _) if key == VK_F3.0 => {
                    window.view_selected(shift);
                    true
                }
                (false, false) if key == VK_DELETE.0 => {
                    window.choose(Wish::Delete);
                    true
                }
                (true, false) if key == VK_A.0 => {
                    window.select_all();
                    true
                }
                _ => false,
            };
        if known {
            return LRESULT(0);
        }
    }
    // SAFETY: forwards to the list's own procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

impl SyncWindow {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => {
                self.layout();
                Some(LRESULT(0))
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                let code = (wparam.0 >> 16) as u32;
                match id {
                    ID_COMPARE => self.start(),
                    ID_CLOSE if self.unpacking.take().is_some() => self.update_status(),
                    ID_STOP => self.stop(),
                    ID_CLOSE if self.scan.borrow().is_some() => self.stop(),
                    ID_CLOSE => self.leave(),
                    ID_SYNC => self.synchronize(),
                    ID_TO_RIGHT => self.choose(Wish::Copy(1)),
                    ID_TO_LEFT => self.choose(Wish::Copy(0)),
                    ID_DELETE => self.choose(Wish::Delete),
                    ID_SKIP => self.choose(Wish::Skip),
                    ID_PROPOSED => self.choose(Wish::Proposed),
                    ID_MODE if code == CBN_SELCHANGE => {
                        let on = self.mode() == Mode::Mirror(1);
                        self.send(self.controls.asymmetric, BM_SETCHECK, usize::from(on), 0);
                        self.mode_changed();
                    }
                    ID_ASYMMETRIC => {
                        let mode = if checked(self.controls.asymmetric) {
                            Mode::Mirror(1)
                        } else {
                            Mode::Both
                        };
                        let index = Mode::ALL.iter().position(|m| *m == mode);
                        self.send(self.controls.mode, CB_SETCURSEL, index.unwrap_or(0), 0);
                        self.mode_changed();
                    }
                    ID_EMPTY => {
                        let copy = checked(self.controls.empty);
                        self.rows.borrow_mut().set_empty_folders(copy);
                        self.show_all();
                    }
                    ID_EQUAL | ID_SHOW_RIGHT | ID_DIFFERENT | ID_SHOW_LEFT | ID_PAIRS
                    | ID_SINGLES => {
                        let shown = self.shown();
                        self.rows.borrow_mut().show(shown);
                        self.show_all();
                    }
                    _ if ID_BROWSE.contains(&id) => self.browse(usize::from(id == ID_BROWSE[1])),
                    _ => return None,
                }
                Some(LRESULT(0))
            }
            // Like a dialog: the focus comes back to the control that had it.
            WM_ACTIVATE => {
                // SAFETY: focus calls on this thread's windows.
                unsafe {
                    if wparam.0 & 0xFFFF == 0 {
                        let focus = GetFocus();
                        if IsChild(self.hwnd, focus).as_bool() {
                            self.last_focus.set(Some(focus));
                        }
                    } else {
                        let target = self.last_focus.get().unwrap_or(self.controls.buttons[0]);
                        let _ = SetFocus(Some(target));
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                self.leave();
                Some(LRESULT(0))
            }
            transfer::WM_APP_SYNCED => {
                self.synchronized(wparam.0);
                Some(LRESULT(0))
            }
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                let list = header.hwndFrom == self.controls.list;
                let mut answer = 0;
                match header.code {
                    LVN_GETDISPINFOW if list => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        self.fill(unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) });
                    }
                    NM_CUSTOMDRAW if list => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        answer = self.color(unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) });
                    }
                    NM_CUSTOMDRAW => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        answer = self.draw_sign(unsafe { &*(lparam.0 as *const NMCUSTOMDRAW) });
                    }
                    NM_CLICK if list => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        let click = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
                        if click.iSubItem == SIGN {
                            self.next_wish(click.iItem);
                        }
                    }
                    _ => return None,
                }
                Some(LRESULT(answer as isize))
            }
            WM_CONTEXTMENU if HWND(wparam.0 as *mut _) == self.controls.list => {
                self.offer_wishes(lparam);
                Some(LRESULT(0))
            }
            WM_APP_SCAN => {
                self.drain();
                Some(LRESULT(0))
            }
            WM_APP_FORGOTTEN => {
                self.ended
                    .borrow_mut()
                    .push_str("COULD NOT BE REMEMBERED for the next time. ");
                self.update_status();
                Some(LRESULT(0))
            }
            WM_APP_UNPACKED => {
                self.unpacked();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == PROGRESS_TIMER => {
                self.update_status();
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
        let dpi = self.dpi();
        let s = |v: i32| v * dpi / 96;
        let (margin, row, gap) = (s(8), s(24), s(6));
        let right = client.right - margin;
        let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            // SAFETY: moves a live child of this window.
            let _ = unsafe { MoveWindow(hwnd, x, y, w.max(0), h.max(0), true) };
        };
        let [l_mode, l_show, l_rows] = c.labels;
        // The folders, and the mask between them.
        let (more, middle) = (s(32), s(150));
        let field = (right - margin - middle - 2 * more - 4 * gap) / 2;
        let mut y = margin;
        let mut x = margin;
        for (side, edit) in c.roots.into_iter().enumerate() {
            place(edit, x, y, field, row);
            place(c.browse[side], x + field + s(2), y, more, row);
            x += field + s(2) + more + gap;
            if side == 0 {
                // The height includes the open list. When its size changes a
                // combo box takes a line of the list that begins like its text.
                let text = get_text(c.mask);
                place(c.mask, x, y, middle, s(260));
                if get_text(c.mask) != text {
                    set_text(c.mask, &text);
                }
                self.send(c.mask, CB_SETEDITSEL, 0, 0xFFFF_0000);
                x += middle + gap;
            }
        }
        y += row + gap + s(2);
        let [compare, sync, stop, close] = c.buttons;
        place(compare, margin, y, s(100), s(28));
        let mut x = margin + s(100) + gap * 2;
        for (above, below, width) in [
            (c.only_marked, c.empty, s(200)),
            (c.asymmetric, c.subfolders, s(96)),
            (c.contents, c.ignore_date, s(96)),
        ] {
            place(above, x, y - s(2), width, s(22));
            place(below, x, y + s(21), width, s(22));
            x += width + gap;
        }
        place(l_show, x, y, s(38), s(28));
        x += s(40);
        for &toggle in &c.shown[..4] {
            place(toggle, x, y, s(34), s(28));
            x += s(36);
        }
        for (i, &toggle) in c.shown[4..].iter().enumerate() {
            place(toggle, x + gap, y - s(2) + i as i32 * s(23), s(84), s(22));
        }
        x += gap + s(84);
        // The rest at the right, or below when there is no room.
        let wide = 3 * s(104) + 2 * gap;
        let mut at = right - wide;
        let mut top = y;
        y += s(43) + gap;
        if at < x + gap {
            (at, top) = (margin, y);
            y += s(28) + gap;
        }
        for button in [sync, stop, close] {
            place(button, at, top, s(104), s(28));
            at += s(104) + gap;
        }
        let below = client.bottom - (bar.bottom - bar.top) - gap - s(28);
        place(c.list, margin, y, right - margin, below - y - gap);
        place(l_rows, margin, below, s(90), s(28));
        let mut x = margin + s(90);
        for &button in &c.wishes {
            place(button, x, below, s(96), s(28));
            x += s(96) + gap;
        }
        x += gap;
        place(l_mode, x, below, s(62), s(28));
        x += s(62);
        place(c.mode, x, below + s(2), (right - x).min(s(400)), s(200));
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

    fn warn(&self, message: &str) {
        crate::ui::dialogs::warn(self.hwnd, "Synchronize folders", message);
    }

    fn send(&self, control: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: sends to a live child; whatever `lparam` points to
        // outlives the call.
        unsafe { SendMessageW(control, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
    }

    fn mode_changed(&self) {
        self.rows.borrow_mut().set_mode(self.mode());
        self.show_all();
    }

    fn shown(&self) -> Shown {
        let [to_right, equal, different, to_left, pairs, singles] =
            self.controls.shown.map(checked);
        Shown {
            to_right,
            equal,
            different,
            to_left,
            pairs,
            singles,
        }
    }

    fn typed_roots(&self) -> [PathBuf; 2] {
        let fields = self.controls.roots;
        fields.map(|field| {
            let text = get_text(field);
            let text = text.trim();
            device::typed(text).unwrap_or_else(|| PathBuf::from(text))
        })
    }

    fn browse(&self, side: usize) {
        let field = self.controls.roots[side];
        let mut from = self.typed_roots()[side].clone();
        if device::is_on(&from) {
            // Windows' window knows nothing of servers.
            from = PathBuf::new();
        }
        if let Some(folder) = file_dialog::ask_folder(self.hwnd, &from) {
            set_text(field, &folder.shown());
        }
        // SAFETY: focuses a live child.
        let _ = unsafe { SetFocus(Some(field)) };
    }

    fn fill_masks(&self) {
        let field = self.controls.mask;
        let shown = get_text(field);
        self.send(field, CB_RESETCONTENT, 0, 0);
        for mask in self.masks.borrow().iter() {
            let mask = HSTRING::from(mask);
            self.send(field, CB_ADDSTRING, 0, mask.as_ptr() as isize);
        }
        set_text(field, &shown);
    }

    /// Keeps the mask for the next time.
    fn remember_mask(&self) {
        let mask = get_text(self.controls.mask);
        if self
            .masks
            .borrow()
            .first()
            .is_some_and(|m| *m == mask.trim())
        {
            return;
        }
        CopySettings::remember(&mut self.masks.borrow_mut(), &mask);
        self.fill_masks();
        let raw = Box::into_raw(Box::new(self.masks.borrow().clone()));
        // SAFETY: on success the main window owns the box; on failure it is
        // reclaimed here.
        unsafe {
            let lparam = LPARAM(raw as isize);
            if PostMessageW(Some(self.main), WM_APP_SYNC_MASKS, WPARAM(0), lparam).is_err() {
                drop(Box::from_raw(raw));
            }
        }
    }

    fn mode(&self) -> Mode {
        // SAFETY: asks a live combo box for its choice.
        let index = unsafe { SendMessageW(self.controls.mode, CB_GETCURSEL, None, None) };
        let mode = usize::try_from(index.0).ok();
        mode.and_then(|i| Mode::ALL.get(i).copied())
            .unwrap_or_default()
    }

    fn start(&self) {
        if self.busy.get() {
            return;
        }
        self.remember_mask();
        let c = &self.controls;
        let marked = self.marked.borrow();
        let only = checked(c.only_marked) && !marked.is_empty();
        let query = Query {
            roots: self.typed_roots(),
            mask: Mask::parse(&get_text(c.mask)),
            subfolders: checked(c.subfolders),
            contents: checked(c.contents),
            ignore_date: checked(c.ignore_date),
            tolerance: self.tolerance.get(),
            only: only.then(|| marked.clone()),
            copied: Default::default(),
        };
        drop(marked);
        self.scan(query);
    }

    fn scan(&self, query: Query) {
        let c = &self.controls;
        // The previous scan, if any, stops when dropped.
        self.scan.take();
        self.unpacking.take();
        self.rows.borrow_mut().clear();
        self.ended.take();
        self.complete.set(false);
        self.show_all();
        if *self.compared.borrow() != query.roots {
            self.ran.set(false);
        }
        self.compared.replace(query.roots.clone());
        self.query.replace(Some(query.clone()));
        let target = self.hwnd.0 as usize;
        let scan = Scan::start(
            query,
            self.archives.clone(),
            Arc::new(fidelity::case_sensitive),
            Some(Keeper {
                dir: self.memory.clone(),
                identify: Arc::new(place),
            }),
            Arc::new(move || {
                let window = Some(HWND(target as *mut _));
                // SAFETY: a closed window makes this fail harmlessly.
                let _ = unsafe { PostMessageW(window, WM_APP_SCAN, WPARAM(0), LPARAM(0)) };
            }),
        );
        self.scan.replace(Some(scan));
        // SAFETY: plain calls on live windows of this thread.
        unsafe {
            let _ = SetTimer(Some(self.hwnd), PROGRESS_TIMER, 200, None);
            let _ = SetFocus(Some(c.list));
        }
        self.update_buttons();
        self.update_status();
    }

    fn stop(&self) {
        if let Some(scan) = self.scan.borrow().as_ref() {
            scan.cancel();
        }
    }

    fn drain(&self) {
        let (batch, done) = match self.scan.borrow().as_ref() {
            Some(scan) => scan.drain(),
            None => return,
        };
        self.rows.borrow_mut().absorb(batch);
        self.set_count(true);
        let Some(summary) = done else {
            return;
        };
        self.scan.take();
        // SAFETY: stops a timer of this live window.
        let _ = unsafe { KillTimer(Some(self.hwnd), PROGRESS_TIMER) };
        self.complete
            .set(!summary.stopped && summary.failed.is_none());
        self.rows.borrow_mut().finish();
        if self.complete.get() {
            self.remember();
        }
        let ending = self.ending(&summary);
        self.ended.borrow_mut().push_str(&ending);
        // Rows may have changed since they were drawn.
        self.show_all();
        if let Some(why) = &summary.failed {
            self.compared.take();
            self.set_status("Nothing was compared.");
            self.warn(why);
        }
    }

    /// Writes down what the folders have in common, on a thread.
    fn remember(&self) {
        let ran = self.ran.replace(false);
        let query = self.query.borrow();
        let rows = self.rows.borrow();
        let Some(memory) = query.as_ref().and_then(|query| rows.memory(query, ran)) else {
            return;
        };
        let target = self.hwnd.0 as usize;
        let forgotten = move || {
            let window = Some(HWND(target as *mut _));
            // SAFETY: a closed window makes this fail harmlessly.
            let _ = unsafe { PostMessageW(window, WM_APP_FORGOTTEN, WPARAM(0), LPARAM(0)) };
        };
        let save = move |memory: Memory| {
            if memory.save().is_err() {
                forgotten();
            }
        };
        let spawned = std::thread::Builder::new()
            .name("sync-memory".to_owned())
            .spawn(move || save(memory));
        if spawned.is_err() {
            forgotten();
        }
    }

    fn ending(&self, summary: &Summary) -> String {
        let number = |count: usize| text::group_digits(count as u64, &self.separator);
        let mut text = String::new();
        if summary.stopped {
            text.push_str("INCOMPLETE, stopped. ");
        }
        if summary.unreadable > 0 {
            text.push_str(&format!("{} not readable. ", number(summary.unreadable)));
        }
        for note in &summary.notes {
            text.push_str(&format!("{note}. "));
        }
        text
    }

    /// The totals, and how far the scan is.
    fn update_status(&self) {
        let sep = &self.separator;
        let totals = self.rows.borrow().totals().text(sep);
        let progress = self.scan.borrow().as_ref().map(Scan::progress);
        let there = self
            .compared
            .borrow()
            .iter()
            .any(|r| device::abilities(r).like_unix);
        let current = |path: &Path| match there {
            true => device::shown_below(&path.to_string_lossy()),
            false => path.display().to_string(),
        };
        match progress {
            Some(progress) if progress.reading.is_some() => self.set_status(&format!(
                "Reading the archive (Esc stops): {}% {}",
                progress.reading.unwrap_or_default(),
                progress.current.shown(),
            )),
            Some(progress) => self.set_status(&format!(
                "Comparing (Esc stops): {} folders, {} files. {}",
                text::group_digits(progress.folders as u64, sep),
                text::group_digits(progress.files as u64, sep),
                current(&progress.current),
            )),
            None if self.rows.borrow().is_read_only() => {
                let found = self.rows.borrow().differences().text(sep);
                let ended = self.ended.borrow();
                self.set_status(&format!(
                    "{ended}Archives are only compared, never changed: {found}."
                ));
            }
            None => {
                let ended = self.ended.borrow();
                let known = self.rows.borrow().is_known();
                let hint = if self.complete.get() && self.mode() == Mode::Both && !known {
                    " First time for these folders: nothing counts as deleted."
                } else {
                    ""
                };
                let found = self.rows.borrow().found().text(sep);
                self.set_status(&format!("{ended}{found}. Proposed: {totals}.{hint}"));
            }
        }
    }

    /// After a change to rows that are already shown.
    fn show_all(&self) {
        self.set_count(false);
        self.update_buttons();
        if self.compared.borrow()[0].as_os_str().is_empty() {
            return;
        }
        self.update_status();
    }

    fn set_count(&self, keep: bool) {
        let count = self.rows.borrow().len();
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

    /// Only what can be done now can be pressed.
    fn update_buttons(&self) {
        let c = &self.controls;
        let scanning = self.scan.borrow().is_some();
        let read_only = self.rows.borrow().is_read_only();
        let ready = self.complete.get() && !scanning && !self.busy.get() && !read_only;
        let (some, work) = {
            let rows = self.rows.borrow();
            let totals = rows.totals();
            let work = totals.copies.iter().chain(&totals.deletes).sum::<usize>();
            (!rows.is_empty(), work > 0)
        };
        let [compare, sync, stop, _] = c.buttons;
        let states = [
            (compare, !self.busy.get()),
            (sync, ready && work),
            (stop, scanning),
            (c.mode, !self.busy.get() && !read_only),
            (c.asymmetric, !self.busy.get() && !read_only),
            (c.only_marked, !self.marked.borrow().is_empty()),
        ];
        let wishes = c.wishes.iter().map(|&button| (button, ready && some));
        // SAFETY: plain calls on live windows of this thread.
        unsafe {
            let focus = GetFocus();
            for (control, on) in states.into_iter().chain(wishes) {
                if IsWindowEnabled(control).as_bool() != on {
                    if !on && focus == control {
                        let _ = SetFocus(Some(c.list));
                    }
                    let _ = EnableWindow(control, on);
                }
            }
        }
    }

    fn selected_rows(&self) -> Vec<usize> {
        let mut rows = Vec::new();
        let mut last = usize::MAX;
        loop {
            // SAFETY: asks a live list for the next selected row.
            let next = unsafe {
                SendMessageW(
                    self.controls.list,
                    LVM_GETNEXTITEM,
                    Some(WPARAM(last)),
                    Some(LPARAM(LVNI_SELECTED as isize)),
                )
            };
            let Ok(next) = usize::try_from(next.0) else {
                return rows;
            };
            rows.push(next);
            last = next;
        }
    }

    fn select_all(&self) {
        let item = LVITEMW {
            state: LVIS_SELECTED,
            stateMask: LVIS_SELECTED,
            ..Default::default()
        };
        // SAFETY: the item outlives the call; -1 means every row.
        unsafe {
            SendMessageW(
                self.controls.list,
                LVM_SETITEMSTATE,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM((&raw const item) as isize)),
            );
        }
    }

    /// Changes what is to be done about the selected rows.
    fn choose(&self, wish: Wish) {
        if !self.complete.get() || self.scan.borrow().is_some() || self.busy.get() {
            return;
        }
        let selected = self.selected_rows();
        let refused = self.rows.borrow_mut().choose(&selected, wish);
        self.show_all();
        if refused > 0 || selected.is_empty() {
            // SAFETY: plays the system warning sound.
            let _ = unsafe { MessageBeep(MB_ICONWARNING) };
        }
        if refused > 0 {
            let count = text::group_digits(refused as u64, &self.separator);
            let rows = if refused == 1 { "row" } else { "rows" };
            self.set_status(&format!(
                "Not possible for {count} of the selected {rows}; left unchanged."
            ));
        }
    }

    fn can_choose(&self) -> bool {
        self.complete.get()
            && self.scan.borrow().is_none()
            && !self.busy.get()
            && !self.rows.borrow().is_read_only()
    }

    /// A click on the sign of a row: the next thing that can be done.
    fn next_wish(&self, row: i32) {
        let Ok(row) = usize::try_from(row) else {
            return;
        };
        if !self.can_choose() {
            return;
        }
        {
            let mut rows = self.rows.borrow_mut();
            let Some((sides, action)) = rows.get(row).map(|(row, action)| (row.sides, action))
            else {
                return;
            };
            let wish = match (sides, action) {
                (_, Action::Nothing) => return,
                ([Some(_), Some(_)], Action::Copy(1)) => Wish::Copy(0),
                ([Some(_), Some(_)], Action::Copy(_)) => Wish::Skip,
                ([Some(_), Some(_)], _) => Wish::Copy(1),
                (_, Action::Copy(_)) => Wish::Delete,
                (_, Action::Delete(_)) => Wish::Skip,
                ([left, _], _) => Wish::Copy(usize::from(left.is_some())),
            };
            // What must not be deleted can still be skipped.
            if rows.choose(&[row], wish) > 0 {
                rows.choose(&[row], Wish::Skip);
            }
        }
        self.show_all();
    }

    /// The menu of the list, at the mouse or for its key.
    fn offer_wishes(&self, at: LPARAM) {
        let mut place = (
            i32::from((at.0 & 0xFFFF) as i16),
            i32::from((at.0 >> 16 & 0xFFFF) as i16),
        );
        if at.0 as i32 == -1 {
            let mut list = RECT::default();
            // SAFETY: an out-parameter for a live child.
            let _ = unsafe { GetWindowRect(self.controls.list, &mut list) };
            place = (list.left + 40, list.top + 40);
        }
        let on = self.can_choose() && !self.selected_rows().is_empty();
        let item = if on { MenuItem::Item } else { MenuItem::Off };
        let file = |right: bool, text| {
            if self.selected(right).is_some() {
                MenuItem::Item(text)
            } else {
                MenuItem::Off(text)
            }
        };
        let menu = [
            item("Copy left to right \u{2192}"),
            item("Copy right to left \u{2190}"),
            item("Delete\tDel"),
            item("Skip"),
            item("As proposed"),
            MenuItem::Line,
            file(false, "View the left file\tF3"),
            file(true, "View the right file\tShift+F3"),
            MenuItem::Line,
            MenuItem::Item("Select all\tCtrl+A"),
        ];
        match dialogs::menu_at(self.hwnd, place, &menu) {
            Some(0) => self.choose(Wish::Copy(1)),
            Some(1) => self.choose(Wish::Copy(0)),
            Some(2) => self.choose(Wish::Delete),
            Some(3) => self.choose(Wish::Skip),
            Some(4) => self.choose(Wish::Proposed),
            Some(6) => self.view_selected(false),
            Some(7) => self.view_selected(true),
            Some(9) => self.select_all(),
            _ => {}
        }
    }

    /// The rows in the colors of their signs.
    fn color(&self, draw: &mut NMLVCUSTOMDRAW) -> u32 {
        match draw.nmcd.dwDrawStage {
            CDDS_PREPAINT if skin::palette().shade.is_some() => CDRF_NOTIFYITEMDRAW,
            CDDS_ITEMPREPAINT => {
                let rows = self.rows.borrow();
                let color = rows.get(draw.nmcd.dwItemSpec).and_then(|(_, a)| sign(a).1);
                if let Some(color) = color {
                    draw.clrText = color;
                }
                CDRF_DODEFAULT
            }
            _ => CDRF_DODEFAULT,
        }
    }

    /// Draws the sign on a button that shows or hides rows.
    fn draw_sign(&self, draw: &NMCUSTOMDRAW) -> u32 {
        let index = self.controls.shown[..4]
            .iter()
            .position(|&button| button == draw.hdr.hwndFrom);
        let Some(index) = index else {
            return CDRF_DODEFAULT;
        };
        if draw.dwDrawStage == CDDS_PREPAINT {
            return CDRF_NOTIFYPOSTPAINT;
        }
        if draw.dwDrawStage != CDDS_POSTPAINT {
            return CDRF_DODEFAULT;
        }
        let actions = [
            Action::Copy(1),
            Action::Nothing,
            Action::Conflict,
            Action::Copy(0),
        ];
        let (text, color) = sign(actions[index]);
        let color = color.filter(|_| skin::palette().shade.is_some());
        let mut text: Vec<u16> = text.encode_utf16().collect();
        let mut place = draw.rc;
        // SAFETY: draws into the DC of this notification, with the font of
        // the window; what was selected before is put back.
        unsafe {
            let normal = skin::palette().bar_text;
            SetTextColor(draw.hdc, color.unwrap_or(normal));
            SetBkMode(draw.hdc, TRANSPARENT);
            let old = SelectObject(draw.hdc, self.font.get().into());
            let flags = DT_CENTER | DT_VCENTER | DT_SINGLELINE;
            DrawTextW(draw.hdc, &mut text, &mut place, flags);
            SelectObject(draw.hdc, old);
        }
        CDRF_DODEFAULT
    }

    /// Asks, showing everything that is to be done, then does it.
    fn synchronize(&self) {
        // SAFETY: reads the state of a live button.
        if !unsafe { IsWindowEnabled(self.controls.buttons[1]) }.as_bool() {
            return;
        }
        let plan = self.rows.borrow().plan(self.compared.borrow().clone());
        if plan.is_empty() {
            return;
        }
        let question = plan.question(&self.separator);
        let weight = if plan.deletes_for_good() {
            Weight::Final
        } else if plan.is_risky() {
            Weight::Careful
        } else {
            Weight::Plain
        };
        let yes = crate::ui::dialogs::ask(self.hwnd, "Synchronize folders", &question, weight);
        // Meanwhile the window may have been closed with the main window.
        if !yes || OPEN.get().is_none() || self.busy.get() {
            return;
        }
        self.busy.set(true);
        self.copied.replace(plan.copied());
        self.update_buttons();
        self.set_status("Synchronizing...");
        if let Err(error) = transfer::synchronize(self.main, self.hwnd, &self.separator, plan) {
            self.busy.set(false);
            self.show_all();
            self.warn(&error.message());
        }
    }

    /// It ended: shows what is left to do, if anything was changed.
    fn synchronized(&self, how: usize) {
        self.busy.set(false);
        self.ran.set(self.ran.get() || how != SYNC_NOT_RUN);
        let query = self.query.borrow().clone();
        match query.filter(|_| how != SYNC_NOT_RUN) {
            Some(mut query) => {
                query.copied = self.copied.take();
                self.scan(query);
                self.ended.replace(
                    if how == SYNC_DONE {
                        "Synchronized. "
                    } else {
                        "NOT EVERYTHING WAS DONE. "
                    }
                    .to_owned(),
                );
            }
            None => self.show_all(),
        }
    }

    /// Closes the window, but not under a running synchronization, whose
    /// window belongs to it.
    fn leave(&self) {
        if self.busy.get() {
            return self.warn("The folders are being synchronized. Stop that first.");
        }
        // SAFETY: destroys this thread's window.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    /// The left file, or the right one if that is asked for or the only one.
    fn selected(&self, right: bool) -> Option<PathBuf> {
        // SAFETY: asks a live list for its focused row.
        let row = unsafe {
            SendMessageW(
                self.controls.list,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_FOCUSED as isize)),
            )
        };
        let rows = self.rows.borrow();
        let (row, _) = rows.get(usize::try_from(row.0).ok()?)?;
        let is_file = |side: usize| row.sides[side].is_some_and(|m| !m.is_folder);
        let side = usize::from(right || !is_file(0));
        is_file(side).then(|| self.compared.borrow()[side].join(row.path(side)))
    }

    fn view_selected(&self, right: bool) {
        let Some(path) = self.selected(right) else {
            return;
        };
        let in_archive = archive::locate(&path).is_some_and(|(_, i)| !i.as_os_str().is_empty());
        if in_archive || device::is_on(&path) {
            return self.unpack(path);
        }
        self.view(viewer::Subject::File(path));
    }

    /// Unpacks a file on a thread and then shows it. Esc stops; so does
    /// another file.
    fn unpack(&self, path: PathBuf) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let doing = match device::is_on(&path) {
            true => "Reading",
            false => "Unpacking",
        };
        self.set_status(&format!("{doing} {name}\u{2026} (Esc stops)"));
        let unpacking = Unpacking {
            path: path.clone(),
            cancel: Arc::default(),
            content: Arc::default(),
        };
        let (cancel, slot) = (unpacking.cancel.clone(), unpacking.content.clone());
        self.unpacking.replace(Some(unpacking));
        let archives = self.archives.clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("unpack".to_owned())
            .spawn(move || {
                let content = match device::is_on(&path) {
                    true => crate::app::viewing::read_from_device(&path, &cancel),
                    false => {
                        let content = archives.content(&path, &cancel);
                        content.map(|c| viewer::Subject::Member(path, Arc::new(c)))
                    }
                };
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(content);
                let window = Some(HWND(target as *mut _));
                // SAFETY: a closed window makes this fail harmlessly.
                let _ = unsafe { PostMessageW(window, WM_APP_UNPACKED, WPARAM(0), LPARAM(0)) };
            });
        if let Err(error) = started {
            self.unpacking.take();
            self.update_status();
            self.warn(&format!("Cannot read the file:\n{error}"));
        }
    }

    fn unpacked(&self) {
        let content = self.unpacking.borrow().as_ref().and_then(|unpacking| {
            let mut slot = unpacking.content.lock().unwrap_or_else(|e| e.into_inner());
            Some((unpacking.path.clone(), slot.take()?))
        });
        // The message of a stopped one may still arrive.
        let Some((path, content)) = content else {
            return;
        };
        self.unpacking.take();
        self.update_status();
        match content {
            Ok(subject) => self.view(subject),
            Err(error) => self.warn(&format!("Cannot view {}:\n{error}", path.shown())),
        }
    }

    fn view(&self, subject: viewer::Subject) {
        if let Err(message) = viewer::open(subject, Vec::new(), self.hwnd) {
            self.warn(&message);
        }
    }

    fn fill(&self, info: &mut NMLVDISPINFOW) {
        let item = &mut info.item;
        if (item.mask & LVIF_TEXT).0 == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let rows = self.rows.borrow();
        let row = usize::try_from(item.iItem).ok();
        let Some((row, action)) = row.and_then(|row| rows.get(row)) else {
            return;
        };
        let size = |side: usize| match row.sides[side] {
            Some(meta) if meta.is_link => "<LINK>".to_owned(),
            Some(meta) if meta.is_folder => "<DIR>".to_owned(),
            Some(meta) => text::group_digits(meta.size, &self.separator),
            None => String::new(),
        };
        let date = |side: usize| {
            let modified = row.sides[side].and_then(|meta| meta.modified);
            modified.map(format::date_time).unwrap_or_default()
        };
        // Only where it is.
        let path = |side: usize| match device::abilities(&self.compared.borrow()[side]).like_unix {
            true => device::shown_below(&row.path(side).to_string_lossy()),
            false => row.path(side).display().to_string(),
        };
        let name = |side: usize| match row.sides[side] {
            Some(_) => path(side),
            // Not even its kind is known.
            None if side == 0 && row.sides == [None, None] => path(0),
            None => String::new(),
        };
        let text = match item.iSubItem {
            0 => name(0),
            1 => size(0),
            2 => date(0),
            SIGN => sign(action).0.to_owned(),
            4 => date(1),
            5 => size(1),
            6 => name(1),
            7 if rows.is_read_only() || action == Action::Nothing => row.reason(),
            7 => format!("{}: {}", action.label(), row.reason()),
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

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::sync::mpsc;
    use std::time::{Instant, SystemTime};

    use ferrum_core::jobs::job::{Answer, Options, Report};
    use ferrum_core::sync::State;
    use ferrum_core::sync::sync_plan::Plan;
    use ferrum_core::testing::{FolderDevice, temp_root};

    use super::*;
    use crate::files::copy_ops::WindowsOps;
    use crate::files::copy_ops::tests::run_steps;

    /// Two folders to synchronize, and where is kept what they had in common.
    pub(crate) struct Pair {
        pub roots: [PathBuf; 2],
        pub memory: PathBuf,
        pub contents: bool,
        copied: Copied,
    }

    impl Pair {
        pub fn new(roots: [PathBuf; 2], memory: PathBuf) -> Self {
            Self {
                roots,
                memory,
                contents: false,
                copied: Copied::default(),
            }
        }

        pub fn compare(&mut self, mode: Mode, ran: bool) -> Rows {
            let query = Query {
                roots: self.roots.clone(),
                mask: Mask::parse(""),
                subfolders: true,
                contents: self.contents,
                ignore_date: false,
                tolerance: Duration::ZERO,
                only: None,
                copied: std::mem::take(&mut self.copied),
            };
            let keeper = Keeper {
                dir: self.memory.clone(),
                identify: Arc::new(place),
            };
            let (tell, told) = mpsc::channel();
            let scan = Scan::start(
                query.clone(),
                Arc::new(WindowsOps),
                Arc::new(fidelity::case_sensitive),
                Some(keeper),
                Arc::new(move || {
                    let _ = tell.send(());
                }),
            );
            let mut rows = Rows::default();
            loop {
                told.recv_timeout(Duration::from_secs(30)).unwrap();
                let (batch, done) = scan.drain();
                rows.absorb(batch);
                if let Some(summary) = done {
                    assert_eq!(summary.failed, None);
                    break;
                }
            }
            rows.finish();
            if let Some(memory) = rows.memory(&query, ran) {
                memory.save().unwrap();
            }
            rows.set_mode(mode);
            rows
        }

        pub fn run(&mut self, plan: &Plan) -> Report {
            self.copied = plan.copied();
            let ready = plan.steps();
            assert!(ready.left_out.is_empty(), "{:?}", ready.left_out);
            run_steps(ready.steps, Options::default(), Answer::Skip)
        }

        /// Does what is proposed, and compares again.
        pub fn synchronize(&mut self, mode: Mode) -> Vec<String> {
            let plan = self.compare(mode, false).plan(self.roots.clone());
            let report = self.run(&plan);
            assert!(report.failed.is_empty(), "{}", report.details());
            lines(&self.compare(mode, true))
        }
    }

    /// What differs: `path action`.
    pub(crate) fn lines(rows: &Rows) -> Vec<String> {
        let line = |(row, action): (&ferrum_core::sync::Row, Action)| {
            let side = usize::from(row.sides[0].is_none());
            let path = device::shown_below(&row.path(side).to_string_lossy());
            (row.state != State::Same).then(|| format!("{path}: {}", action.label()))
        };
        (0..rows.len()).filter_map(|i| line(rows.get(i)?)).collect()
    }

    struct Here(PathBuf);

    impl Here {
        fn new(name: &str) -> Self {
            let folder = temp_root().join(format!("fn-synced-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(folder.join("here")).unwrap();
            Self(folder)
        }

        fn put(&self, name: &str, text: &str, seconds: u64) {
            let path = self.0.join("here").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            let file = fs::File::options().write(true).open(path).unwrap();
            // Finer than any server knows it.
            let date = Duration::from_millis(1_700_000_000_123 + seconds * 1000);
            file.set_modified(SystemTime::UNIX_EPOCH + date).unwrap();
        }

        fn read(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.0.join("here").join(name)).ok()
        }

        fn with(&self, server: &FolderDevice) -> Pair {
            let there = server.root().join("Storage");
            Pair::new([self.0.join("here"), there], self.0.join("memory"))
        }
    }

    impl Drop for Here {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Many files at a time to a server and, moved, back.
    fn many_at_once(name: &str, there: &Path) {
        use crate::files::copy_ops::tests::run_job;
        use ferrum_core::jobs::plan::Operation;
        let here = Here::new(&format!("{name}-many"));
        let text = |number: usize| format!("{number} ").repeat(number * 50);
        for number in 0..90 {
            here.put(&format!("many/{}/{number}", number % 9), &text(number), 0);
        }
        fs::create_dir(here.0.join("back")).unwrap();
        let names = ["many".into()];
        let run = |operation, from: &Path, to: &Path| {
            let started = Instant::now();
            let what = (from, &names[..], to);
            let report = run_job(operation, what, true, Options::default(), Answer::Stop);
            let failed = (
                &report.failed,
                &report.kept,
                &report.leftovers,
                report.not_run,
            );
            assert_eq!(failed, (&vec![], &vec![], &vec![], 0), "{name}");
            assert_eq!(report.done.files, 90);
            started.elapsed()
        };
        let mut took = Vec::new();
        for at_once in [1, 3] {
            let mut tuning = ferrum_core::tuning::get().clone();
            tuning.numbers.files_at_once = at_once;
            ferrum_core::tuning::set(&tuning);
            let up = run(Operation::Copy, &here.0.join("here"), there);
            let down = run(Operation::Move, there, &here.0.join("back"));
            assert!(!device::exists(&there.join("many")));
            for number in 0..90 {
                let path = here.0.join(format!("back/many/{}/{number}", number % 9));
                assert_eq!(fs::read_to_string(path).unwrap(), text(number));
            }
            fs::remove_dir_all(here.0.join("back/many")).unwrap();
            took.push((up, down));
        }
        println!(
            "{name}: 90 files up and down {:?}, three at a time {:?}",
            took[0], took[1]
        );
    }

    /// With a folder of a real server that is empty, and is so afterwards.
    pub(crate) fn with_a_real_server(name: &str, there: &Path) {
        many_at_once(name, there);
        let started = Instant::now();
        let here = Here::new(name);
        here.put("top.txt", "top", 0);
        for number in 0..30 {
            let file = format!("tree/{}/it's {number} & more.txt", number % 6);
            here.put(&file, &"text ".repeat(number), number as u64);
        }
        let put = |name: &str, text: &str| {
            let size = text.len() as u64;
            device::write(
                &there.join(name),
                size,
                None,
                &mut std::io::Cursor::new(text),
            )
            .unwrap();
        };
        device::make_folder(&there.join("theirs")).unwrap();
        put("theirs/deep.txt", "from there");
        let mut pair = Pair::new([here.0.join("here"), there.to_path_buf()], here.0.join("m"));
        assert_eq!(pair.synchronize(Mode::Both), [""; 0], "{name}");
        assert_eq!(here.read("theirs/deep.txt").as_deref(), Some("from there"));
        assert_eq!(lines(&pair.compare(Mode::Both, false)), [""; 0], "{name}");
        pair.contents = true;
        assert_eq!(lines(&pair.compare(Mode::Both, false)), [""; 0], "{name}");
        pair.contents = false;

        // Changed here, deleted here, and new there with names in two cases.
        here.put("top.txt", "changed", 100);
        fs::remove_dir_all(here.0.join("here/tree")).unwrap();
        put("a", "small");
        put("A", "large");
        let rows = pair.compare(Mode::Both, false);
        assert_eq!(
            (rows.totals().deletes, rows.totals().conflicts),
            ([0, 37], 1)
        );
        let left = pair.synchronize(Mode::Both);
        assert_eq!(left.len(), 1, "{name}: {left:?}");
        let text = |name: &str| device::read_whole(&there.join(name), 100, &|| true).unwrap();
        assert_eq!(
            (text("a"), text("A")),
            (b"small".to_vec(), b"large".to_vec())
        );
        assert_eq!(text("top.txt"), b"changed");
        assert!(!device::exists(&there.join("tree")));

        // From one folder of the server to another there.
        let (from, to) = (there.join("theirs"), there.join("second"));
        device::make_folder(&to).unwrap();
        let mut both = Pair::new([from, to.clone()], here.0.join("m"));
        assert_eq!(both.synchronize(Mode::Mirror(1)), [""; 0], "{name}");
        both.contents = true;
        assert_eq!(lines(&both.compare(Mode::Mirror(1), false)), [""; 0]);
        for name in ["a", "A", "top.txt", "theirs", "second"] {
            let failed = device::delete(&there.join(name), &mut |_| true).unwrap();
            assert!(failed.is_empty(), "{failed:?}");
        }
        println!("{name}: synchronized in {:?}", started.elapsed());
    }

    #[test]
    fn folders_here_and_on_a_server_become_the_same() {
        let here = Here::new("both");
        let server = FolderDevice::serve("sync-both");
        here.put("new/deep/one", "1", 0);
        here.put("newer", "from here", 0);
        server.put("Storage/theirs/two", "2");
        server.put("Storage/three", "3");
        let mut pair = here.with(&server);
        let rows = pair.compare(Mode::Both, false);
        assert_eq!(rows.totals().copies, [3, 4]);
        let question = rows.plan(pair.roots.clone()).question(",");
        assert!(question.contains("Right: ssh://sync-both/Storage"));
        assert_eq!(pair.synchronize(Mode::Both), [""; 0]);
        assert_eq!(here.read("theirs/two").as_deref(), Some("2"));
        let files = server.files();
        assert!(files.contains(&"Storage/new/deep/one=1".to_owned()));

        // What was deleted here goes there as well, but not what is new in it.
        fs::remove_dir_all(here.0.join("here/new")).unwrap();
        fs::remove_file(here.0.join("here/three")).unwrap();
        let rows = pair.compare(Mode::Both, false);
        assert_eq!(rows.totals().deletes, [0, 4]);
        let plan = rows.plan(pair.roots.clone());
        assert!(plan.deletes_for_good());
        let question = plan.question(",");
        assert!(question.contains("Delete from the right, for good: 4 items"));
        assert!(!question.contains("Recycle Bin: "), "{question}");
        server.put("Storage/new/deep/late", "just now");
        let report = pair.run(&plan);
        assert_eq!(report.failed.len(), 1, "{}", report.details());
        let files = server.files();
        assert!(!files.iter().any(|file| file.contains("three")));
        assert!(files.contains(&"Storage/new/deep/late=just now".to_owned()));
        assert!(files.contains(&"Storage/new/deep/one=1".to_owned()));
        // Now with that file as well.
        assert_eq!(pair.synchronize(Mode::Mirror(1)), [""; 0]);
        assert_eq!(
            server.files(),
            ["Storage/newer=from here", "Storage/theirs/two=2"]
        );
    }

    #[test]
    fn a_server_that_keeps_no_dates_is_known_all_the_same() {
        let here = Here::new("dates");
        let server = FolderDevice::serve("sync-dates");
        server.forget_dates();
        here.put("a", "one", 0);
        here.put("b", "two", 0);
        let mut pair = here.with(&server);
        assert_eq!(pair.synchronize(Mode::Both), [""; 0]);
        // Also without what was copied, from what is remembered.
        assert_eq!(lines(&pair.compare(Mode::Both, false)), [""; 0]);
        // A change is seen, of the same size and with an old date, too.
        here.put("a", "ONE", 5);
        server.put("Storage/b", "TWO");
        assert_eq!(
            lines(&pair.compare(Mode::Both, false)),
            ["a: Copy right", "b: Copy left"]
        );
        assert_eq!(pair.synchronize(Mode::Both), [""; 0]);
        assert_eq!(server.files(), ["Storage/a=ONE", "Storage/b=TWO"]);
        assert_eq!(here.read("b").as_deref(), Some("TWO"));
    }

    #[test]
    fn names_that_windows_cannot_have_stay_on_the_server() {
        let here = Here::new("names");
        let server = FolderDevice::serve("sync-names");
        let odd = ferrum_core::remote::servers::shown_name(br"a\b");
        server.put(&format!("Storage/{odd}/in"), "1");
        server.put("Storage/plain", "2");
        let mut pair = here.with(&server);
        let rows = pair.compare(Mode::Both, false);
        assert_eq!(
            lines(&rows),
            [r"plain: Copy left", r"a\b: Skip", r"a\b/in: Skip"]
        );
        assert!(rows.get(1).unwrap().0.reason().contains("Windows cannot"));
        let left = pair.synchronize(Mode::Both);
        assert_eq!(left, [r"a\b: Skip", r"a\b/in: Skip"]);
        assert_eq!(pair.synchronize(Mode::Mirror(1)), [""; 0]);
        assert_eq!(server.files(), ["Storage/plain=2"]);
    }

    #[test]
    fn contents_on_a_server_are_compared() {
        let here = Here::new("contents");
        let server = FolderDevice::serve("sync-contents");
        for (name, text) in [("same", "abcdefgh"), ("other", "abcdefgh")] {
            here.put(name, text, 0);
        }
        server.put("Storage/same", "abcdefgh");
        server.put("Storage/other", "abcdEfgh");
        let mut pair = here.with(&server);
        pair.contents = true;
        let found = lines(&pair.compare(Mode::Mirror(1), false));
        assert_eq!(found, ["other: Copy right"]);
        // Both on servers.
        let second = FolderDevice::serve("sync-contents-2");
        second.put("Storage/same", "abcdefgh");
        second.put("Storage/other", "abcdefgh");
        pair.roots[0] = second.root().join("Storage");
        let started = Instant::now();
        let found = lines(&pair.compare(Mode::Mirror(1), false));
        assert_eq!(found, ["other: Copy right"]);
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
