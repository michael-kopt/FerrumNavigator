//! Ctrl+Shift+S synchronize folders: one top-level window with the two
//! folders, what to compare and in which direction, and a list of what
//! differs with the proposed action. The comparison runs in
//! `ferrum_core::sync` on a worker thread that posts `WM_APP_SCAN` here.
//!
//! The proposals can be changed for the selected rows. Nothing is written
//! until the user confirms the whole plan, which `transfer` then carries
//! out; afterwards the folders are compared again, so what is left shows.
//!
//! Each complete comparison of folders that were synchronized before, or
//! just now, renews what is remembered of them (`ferrum_core::sync_memory`).
//!
//! An archive, or a folder in one, can take the place of a folder. Then the
//! window only shows what differs, and nothing can be chosen or run.
//!
//! Keys are those of a dialog (see `find`): Enter compares. Esc stops a
//! running comparison, otherwise closes. In the list F3 views the left file
//! (the right one, if there is no other), and Shift+F3 the right one. Del
//! deletes the selected items, once confirmed, and Ctrl+A selects all.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrum_core::archive::{self, Archives};
use ferrum_core::mask::Mask;
use ferrum_core::sync::{Mode, Query, Rows, Scan, Summary, Wish};
use ferrum_core::sync_memory::{Keeper, Memory};
use ferrum_core::text;
use ferrum_core::zip::Content;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, HBRUSH, HFONT, HGDIOBJ,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT,
    LVIS_SELECTED, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVN_GETDISPINFOW, LVNI_FOCUSED, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVSICF_NOINVALIDATEALL, LVSICF_NOSCROLL, NMHDR, NMLVDISPINFOW, WC_BUTTONW, WC_COMBOBOXW,
    WC_EDITW, WC_LISTVIEWW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, GetKeyState, IsWindowEnabled, SetFocus, VK_A, VK_CONTROL, VK_DELETE,
    VK_F3, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, CS_DBLCLKS,
    CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, GetWindowRect, HMENU, IDC_ARROW, IDYES, IsChild, IsDialogMessageW, IsIconic,
    KillTimer, LoadCursorW, MB_DEFBUTTON2, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG,
    MessageBoxW, MoveWindow, NONCLIENTMETRICSW, PostMessageW, RegisterClassExW,
    SPI_GETNONCLIENTMETRICS, SW_RESTORE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DPICHANGED, WM_KEYDOWN,
    WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, Result, w};

use crate::accessible;
use crate::find::{checked, get_text, set_text};
use crate::panel_view::Palette;
use crate::transfer::{self, SYNC_DONE, SYNC_NOT_RUN};
use crate::{fidelity, format, viewer};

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
const ID_SAME: u16 = 107;
const ID_STOP: u16 = 120;
const ID_SYNC: u16 = 121;
const ID_TO_RIGHT: u16 = 122;
const ID_TO_LEFT: u16 = 123;
const ID_DELETE: u16 = 124;
const ID_SKIP: u16 = 125;
const ID_PROPOSED: u16 = 126;
const ID_LIST: u16 = 130;
const ID_STATUS: u16 = 131;

const COLUMNS: [(&str, i32, bool); 7] = [
    ("Name", 260, false),
    ("Left size", 85, true),
    ("Left modified", 120, false),
    ("Action", 100, false),
    ("Right size", 85, true),
    ("Right modified", 120, false),
    ("Comparison", 270, false),
];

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
    same: HWND,
    /// Compare, Synchronize, Stop, Close.
    buttons: [HWND; 4],
    /// What to do with the selected rows.
    wishes: [HWND; 5],
    list: HWND,
    status: HWND,
    labels: [HWND; 6],
    /// Every child, for fonts.
    all: Vec<HWND>,
}

/// A file of an archive on its way to the viewer.
struct Unpacking {
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    content: Arc<Mutex<Option<std::io::Result<Content>>>>,
}

impl Drop for Unpacking {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct SyncWindow {
    hwnd: HWND,
    main: HWND,
    palette: Cell<Palette>,
    separator: String,
    tolerance: Cell<Duration>,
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
        hIcon: crate::chrome::app_icon(),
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

/// Opens the window, or brings back the open one. The panels' folders fill
/// the fields unless there is a comparison to look at.
pub fn open(
    folders: [PathBuf; 2],
    tolerance: Duration,
    palette: Palette,
    separator: &str,
    memory: PathBuf,
    archives: Arc<Archives>,
    main: HWND,
) {
    let hwnd = match OPEN.get() {
        Some(hwnd) => hwnd,
        None => match create(palette, separator, memory, archives, main) {
            Ok(hwnd) => hwnd,
            Err(_) => return,
        },
    };
    let Some(window) = window_of(hwnd) else {
        return;
    };
    window.palette.set(palette);
    window.tolerance.set(tolerance);
    let unused =
        window.scan.borrow().is_none() && *window.compared.borrow() == <[PathBuf; 2]>::default();
    if unused {
        for (field, folder) in window.controls.roots.iter().zip(&folders) {
            set_text(*field, &folder.display().to_string());
        }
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

fn create(
    palette: Palette,
    separator: &str,
    memory: PathBuf,
    archives: Arc<Archives>,
    main: HWND,
) -> Result<HWND> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let mut near = RECT::default();
    // SAFETY: `main` is the live main window; `near` is an out-parameter.
    let dpi = unsafe {
        let _ = GetWindowRect(main, &mut near);
        GetDpiForWindow(main).max(96) as i32
    };
    let (width, height) = (1110 * dpi / 96, 640 * dpi / 96);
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
            let edge = if matches!(id, ID_LEFT | ID_RIGHT | ID_MASK | ID_LIST) {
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
        // Created in tab order; each label comes just before its field so
        // its Alt+letter moves there.
        let l_left = make(WC_STATICW, w!("&Left folder:"), SS_CENTERIMAGE, 0)?;
        let left = make(WC_EDITW, PCWSTR::null(), edit, ID_LEFT)?;
        let l_right = make(WC_STATICW, w!("&Right folder:"), SS_CENTERIMAGE, 0)?;
        let right = make(WC_EDITW, PCWSTR::null(), edit, ID_RIGHT)?;
        let l_mask = make(WC_STATICW, w!("&Files:"), SS_CENTERIMAGE, 0)?;
        let mask = make(WC_EDITW, w!("*"), edit, ID_MASK)?;
        let hint = make(
            WC_STATICW,
            w!("*.doc;*.txt, or after | what to leave out: *|*.tmp;.git\\"),
            SS_CENTERIMAGE,
            0,
        )?;
        let subfolders = make(WC_BUTTONW, w!("S&ubfolders"), check, ID_SUBFOLDERS)?;
        let contents = make(WC_BUTTONW, w!("&By contents"), check, ID_CONTENTS)?;
        let l_mode = make(WC_STATICW, w!("&Direction:"), SS_CENTERIMAGE, 0)?;
        let list_style = tab | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0;
        let mode = make(WC_COMBOBOXW, PCWSTR::null(), list_style, ID_MODE)?;
        let same = make(WC_BUTTONW, w!("S&how the same files too"), check, ID_SAME)?;
        let compare = make(
            WC_BUTTONW,
            w!("&Compare"),
            tab | BS_DEFPUSHBUTTON,
            ID_COMPARE,
        )?;
        let sync = make(WC_BUTTONW, w!("&Synchronize..."), tab, ID_SYNC)?;
        let stop = make(WC_BUTTONW, w!("Sto&p"), tab, ID_STOP)?;
        let close = make(WC_BUTTONW, w!("Close"), tab, ID_CLOSE)?;
        let report = LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS;
        let list = make(WC_LISTVIEWW, PCWSTR::null(), tab | report, ID_LIST)?;
        accessible::name(list, "Differences");
        let l_rows = make(WC_STATICW, w!("Selected rows:"), SS_CENTERIMAGE, 0)?;
        let wishes = [
            make(WC_BUTTONW, w!("Copy ri&ght"), tab, ID_TO_RIGHT)?,
            make(WC_BUTTONW, w!("Copy l&eft"), tab, ID_TO_LEFT)?,
            make(WC_BUTTONW, w!("Dele&te"), tab, ID_DELETE)?,
            make(WC_BUTTONW, w!("S&kip"), tab, ID_SKIP)?,
            make(WC_BUTTONW, w!("As pr&oposed"), tab, ID_PROPOSED)?,
        ];
        let status = make(STATUS_CLASS, PCWSTR::null(), SBARS_SIZEGRIP, ID_STATUS)?;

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
        SendMessageW(subfolders, BM_SETCHECK, Some(WPARAM(1)), None);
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
                same,
                buttons: [compare, sync, stop, close],
                wishes,
                list,
                status,
                labels: [l_left, l_right, l_mask, hint, l_mode, l_rows],
                all,
            },
        )
    };
    let window = Box::new(SyncWindow {
        hwnd,
        main,
        palette: Cell::new(palette),
        separator: separator.to_owned(),
        tolerance: Cell::default(),
        controls,
        font: Cell::default(),
        rows: RefCell::default(),
        scan: RefCell::default(),
        compared: RefCell::default(),
        query: RefCell::default(),
        complete: Cell::default(),
        busy: Cell::default(),
        ran: Cell::default(),
        memory,
        archives,
        unpacking: RefCell::default(),
        ended: RefCell::default(),
        last_focus: Cell::default(),
    });
    // SAFETY: the pointer stays valid until WM_NCDESTROY takes it back.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(window) as isize) };
    OPEN.set(Some(hwnd));
    if let Some(window) = window_of(hwnd) {
        window.update_font();
        window
            .set_status("Press Enter to compare. No file is changed until you have confirmed it.");
    }
    // SAFETY: shows the new window of this thread.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNORMAL) };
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
                        self.rows.borrow_mut().set_mode(self.mode());
                        self.show_all();
                    }
                    ID_SAME => {
                        let show = checked(self.controls.same);
                        self.rows.borrow_mut().show_same(show);
                        self.show_all();
                    }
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
                if header.hwndFrom != self.controls.list || header.code != LVN_GETDISPINFOW {
                    return None;
                }
                // SAFETY: for LVN_GETDISPINFOW lParam is an NMLVDISPINFOW
                // that the list owns for this call.
                self.fill(unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) });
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
        let (margin, row, gap, label) = (s(10), s(24), s(6), s(90));
        let right = client.right - margin;
        let field = margin + label;
        let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
            // SAFETY: moves a live child of this window.
            let _ = unsafe { MoveWindow(hwnd, x, y, w.max(0), h, true) };
        };
        let [l_left, l_right, l_mask, hint, l_mode, l_rows] = c.labels;
        let mut y = margin;
        for (text, edit) in [(l_left, c.roots[0]), (l_right, c.roots[1])] {
            place(text, margin, y, label, row);
            place(edit, field, y, right - field, row);
            y += row + gap;
        }
        place(l_mask, margin, y, label, row);
        place(c.mask, field, y, s(250), row);
        let x = field + s(250) + gap;
        let checks = right - s(210);
        place(hint, x, y, checks - gap - x, row);
        place(c.subfolders, checks, y, s(95), row);
        place(c.contents, checks + s(100), y, s(110), row);
        y += row + gap;
        place(l_mode, margin, y, label, row);
        // The height includes the open list.
        place(c.mode, field, y, s(400), s(200));
        place(c.same, field + s(400) + gap * 2, y, s(200), row);
        y += row + gap + s(4);
        for (i, &button) in c.buttons.iter().enumerate() {
            place(button, field + i as i32 * (s(104) + gap), y, s(104), s(28));
        }
        y += s(28) + gap + s(2);
        let below = client.bottom - (bar.bottom - bar.top) - gap - s(28);
        place(c.list, margin, y, right - margin, below - y - gap);
        place(l_rows, margin, below, label, s(28));
        for (i, &button) in c.wishes.iter().enumerate() {
            place(
                button,
                field + i as i32 * (s(104) + gap),
                below,
                s(104),
                s(28),
            );
        }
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
        // SAFETY: a modal message box owned by this window.
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(message),
                TITLE,
                MB_OK | MB_ICONWARNING,
            );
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
        let c = &self.controls;
        self.scan(Query {
            roots: c.roots.map(|field| PathBuf::from(get_text(field).trim())),
            mask: Mask::parse(&get_text(c.mask)),
            subfolders: checked(c.subfolders),
            contents: checked(c.contents),
            tolerance: self.tolerance.get(),
        });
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
                identify: Arc::new(fidelity::place),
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
        match progress {
            Some(progress) if progress.reading.is_some() => self.set_status(&format!(
                "Reading the archive (Esc stops): {}% {}",
                progress.reading.unwrap_or_default(),
                progress.current.display(),
            )),
            Some(progress) => self.set_status(&format!(
                "Comparing (Esc stops): {} folders, {} files. {}",
                text::group_digits(progress.folders as u64, sep),
                text::group_digits(progress.files as u64, sep),
                progress.current.display(),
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
                self.set_status(&format!("{ended}Proposed: {totals}.{hint}"));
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
        let (icon, default) = if plan.is_risky() {
            (MB_ICONWARNING, MB_DEFBUTTON2)
        } else {
            (MB_ICONQUESTION, Default::default())
        };
        let question = HSTRING::from(plan.question(&self.separator));
        // SAFETY: a modal message box owned by this window.
        let answer =
            unsafe { MessageBoxW(Some(self.hwnd), &question, TITLE, MB_YESNO | icon | default) };
        // Meanwhile the window may have been closed with the main window.
        if answer != IDYES || OPEN.get().is_none() || self.busy.get() {
            return;
        }
        self.busy.set(true);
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
            Some(query) => {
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
        if archive::locate(&path).is_some_and(|(_, inside)| !inside.as_os_str().is_empty()) {
            return self.unpack(path);
        }
        self.view(viewer::Subject::File(path));
    }

    /// Unpacks a file on a thread and then shows it. Esc stops; so does
    /// another file.
    fn unpack(&self, path: PathBuf) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.set_status(&format!("Unpacking {name}\u{2026} (Esc stops)"));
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
                let content = archives.content(&path, &cancel);
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(content);
                let window = Some(HWND(target as *mut _));
                // SAFETY: a closed window makes this fail harmlessly.
                let _ = unsafe { PostMessageW(window, WM_APP_UNPACKED, WPARAM(0), LPARAM(0)) };
            });
        if let Err(error) = started {
            self.unpacking.take();
            self.update_status();
            self.warn(&format!("Cannot unpack the file:\n{error}"));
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
            Ok(content) => self.view(viewer::Subject::Member(path, Arc::new(content))),
            Err(error) => self.warn(&format!("Cannot view {}:\n{error}", path.display())),
        }
    }

    fn view(&self, subject: viewer::Subject) {
        if let Err(message) = viewer::open(subject, self.palette.get(), self.hwnd) {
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
        let text = match item.iSubItem {
            0 => {
                let side = usize::from(row.sides[0].is_none());
                row.path(side).display().to_string()
            }
            1 => size(0),
            2 => date(0),
            3 if rows.is_read_only() => String::new(),
            3 => action.label().to_owned(),
            4 => size(1),
            5 => date(1),
            6 => row.reason(),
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
