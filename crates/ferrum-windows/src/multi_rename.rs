//! Ctrl+M multi-rename: rules at the top, below them a list of every item
//! with its present name, its new one and whether that can be used. The
//! list follows each change of the rules; nothing is written before Rename.
//!
//! The items and their order are those the panel had when the window was
//! opened. Reading their folders and renaming run on other threads
//! (`ferrum_core::rename_job`), which post here when they are done. The main
//! window hears what was renamed (`WM_APP_RENAMED`) and keeps the presets
//! (`WM_APP_PRESETS`).
//!
//! Like the find window this one gets its dialog keys from the main message
//! loop: Enter renames, Esc stops a running rename, otherwise closes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use ferrum_core::rename::{self, Case, Check, Folders, Item, Preset, Renamer, Rules};
use ferrum_core::rename_job::{Outcome, RenameJob, Renamed, Work};
use ferrum_core::text::group_digits;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, HBRUSH, HFONT, HGDIOBJ, InvalidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    EM_SETSEL, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCOLUMNW, LVIF_TEXT,
    LVM_INSERTCOLUMNW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVN_GETDISPINFOW,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHOWSELALWAYS,
    LVS_SINGLESEL, NMHDR, NMLVDISPINFOW, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW, WC_LISTVIEWW,
    WC_STATICW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, EN_CHANGE, ES_AUTOHSCROLL,
    GWLP_USERDATA, GetClientRect, GetDlgItem, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW, IsChild, IsDialogMessageW, IsIconic,
    KillTimer, LoadCursorW, MB_ICONWARNING, MB_OK, MSG, MessageBoxW, MoveWindow, NONCLIENTMETRICSW,
    PostMessageW, RegisterClassExW, SPI_GETNONCLIENTMETRICS, SW_RESTORE, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_DPICHANGED, WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WM_TIMER,
    WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT,
    WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::accessible;
use crate::copy_ops::WindowsOps;
use crate::format::local_day;
use crate::transfer;

/// To the main window: lParam is a `Box<Vec<(PathBuf, PathBuf)>>`, old and
/// new paths of renamed items.
pub const WM_APP_RENAMED: u32 = WM_APP + 60;
/// To the main window: lParam is a `Box<Vec<Preset>>`, all of them.
pub const WM_APP_PRESETS: u32 = WM_APP + 61;
/// From the folder reader: lParam is a `Box<(u32, Folders)>`.
const WM_APP_FOLDERS: u32 = WM_APP + 62;
/// The rename ended.
const WM_APP_DONE: u32 = WM_APP + 63;

const CLASS: PCWSTR = w!("FerrumRename");
const STATUS_CLASS: PCWSTR = w!("msctls_statusbar32");
const SB_SETTEXTW: u32 = 0x040B;
const SBARS_SIZEGRIP: u32 = 0x0100;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const SS_CENTERIMAGE: u32 = 0x0200;
const SS_NOPREFIX: u32 = 0x0080;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_SETCURSEL: u32 = 0x014E;
const CBN_SELCHANGE: u32 = 1;
const CBS_DROPDOWN: u32 = 0x0002;
const CBS_DROPDOWNLIST: u32 = 0x0003;
const CBS_AUTOHSCROLL: u32 = 0x0040;

const PROGRESS_TIMER: usize = 1;
/// With many items the preview waits for a pause in the typing.
const PREVIEW_TIMER: usize = 2;
const MANY: usize = 2000;

const ID_RENAME: u16 = 1;
const ID_CLOSE: u16 = 2;
const ID_NAME: u16 = 101;
const ID_EXTENSION: u16 = 102;
const ID_FIND: u16 = 103;
const ID_REPLACE: u16 = 104;
const ID_REGEX: u16 = 105;
const ID_MATCH_CASE: u16 = 106;
const ID_CASE: u16 = 107;
const ID_PRESET: u16 = 108;
const ID_SAVE: u16 = 109;
const ID_DELETE: u16 = 110;
const ID_UNDO: u16 = 111;
const ID_LIST: u16 = 130;
const ID_STATUS: u16 = 131;
/// Labels: this plus the id of their field.
const LABEL: u16 = 200;
const ID_HINT: u16 = 200;

const HINT: PCWSTR = w!(
    "[N] name   [N2-5] its characters 2 to 5   [E] extension   [P] parent folder   [C] counter   \
     [C10+5:3] from 10 in steps of 5, three digits   [Y] [M] [D] modified   [[ ]] brackets.   \
     In a regular expression $1 is the first group."
);

const COLUMNS: [(&str, i32); 4] = [
    ("Name", 230),
    ("New name", 230),
    ("Check", 210),
    ("Folder", 210),
];

const CASES: [&str; 5] = [
    "Unchanged",
    "all small letters",
    "ALL CAPITALS",
    "First letter capital",
    "Each Word Capital",
];

thread_local! {
    static OPEN: Cell<Option<HWND>> = const { Cell::new(None) };
    /// What the last rename did, for Undo, also from a new window.
    static LAST: RefCell<(PathBuf, Vec<Renamed>)> =
        const { RefCell::new((PathBuf::new(), Vec::new())) };
}

struct Window {
    hwnd: HWND,
    main: HWND,
    separator: String,
    font: Cell<HFONT>,
    root: PathBuf,
    items: RefCell<Vec<Item>>,
    names: RefCell<Vec<std::result::Result<String, String>>>,
    checks: RefCell<Vec<Check>>,
    /// `None` while they are read, `reading` being the latest request.
    folders: RefCell<Option<Folders>>,
    reading: Cell<u32>,
    presets: RefCell<Vec<Preset>>,
    job: RefCell<Option<RenameJob>>,
    undoing: Cell<bool>,
    /// The result of the last rename, shown until the rules change.
    note: RefCell<String>,
    /// The fields are being filled in by the program.
    filling: Cell<bool>,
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

/// Opens the window for `items`, in place of an earlier one. While that one
/// is renaming it only comes to the front. `root` is the panel's folder.
pub fn open(main: HWND, separator: &str, root: PathBuf, items: Vec<Item>, presets: Vec<Preset>) {
    if let Some(window) = OPEN.get().and_then(window_of) {
        if window.job.borrow().is_some() {
            window.come_forward();
            return;
        }
        close();
    }
    let count = items.len();
    let window = Window {
        hwnd: HWND::default(),
        main,
        separator: separator.to_owned(),
        font: Cell::new(HFONT::default()),
        root,
        items: RefCell::new(items),
        names: RefCell::default(),
        checks: RefCell::default(),
        folders: RefCell::new(None),
        reading: Cell::new(0),
        presets: RefCell::new(presets),
        job: RefCell::new(None),
        undoing: Cell::new(false),
        note: RefCell::default(),
        filling: Cell::new(false),
        last_focus: Cell::new(None),
    };
    let Ok(hwnd) = create(window) else {
        return;
    };
    if let Some(window) = window_of(hwnd) {
        window.send(ID_LIST, LVM_SETITEMCOUNT, count, 0);
        window.update_font();
        window.fill_presets("");
        window.set_rules(&Rules::default());
        window.read_folders();
        window.come_forward();
        window.focus(ID_NAME);
    }
}

/// Gives the window its dialog keys; `true` means the message was handled.
pub fn translate(msg: &MSG) -> bool {
    let Some(hwnd) = OPEN.get() else {
        return false;
    };
    // SAFETY: `msg` came from GetMessageW; `hwnd` is a live window of this
    // thread. Only messages for it or its children are taken.
    unsafe { IsDialogMessageW(hwnd, msg).as_bool() }
}

/// Closes the window. A running rename stops after its present item first.
pub fn close() {
    if let Some(hwnd) = OPEN.get() {
        // SAFETY: destroys this thread's window; WM_NCDESTROY frees it.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}

fn create(window: Window) -> Result<HWND> {
    // SAFETY: a null module name returns the running executable's handle.
    let instance = unsafe { GetModuleHandleW(None)? };
    let mut near = RECT::default();
    // SAFETY: `main` is the live main window; `near` is an out-parameter.
    let dpi = unsafe {
        let _ = GetWindowRect(window.main, &mut near);
        GetDpiForWindow(window.main).max(96) as i32
    };
    let (width, height) = (930 * dpi / 96, 640 * dpi / 96);
    let x = near.left + ((near.right - near.left) - width).max(0) / 2;
    let y = near.top + ((near.bottom - near.top) - height).max(0) / 2;
    // SAFETY: the class is registered and all strings outlive the calls. The
    // window's data is stored right after it was made and freed in
    // WM_NCDESTROY.
    let hwnd = unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            w!("Multi-rename"),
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
        let raw = Box::into_raw(Box::new(Window { hwnd, ..window }));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        hwnd
    };
    OPEN.set(Some(hwnd));
    let plain = WINDOW_EX_STYLE::default();
    let edge = WS_EX_CLIENTEDGE;
    let tab = WS_TABSTOP.0;
    let edit = tab | ES_AUTOHSCROLL as u32;
    let check = tab | BS_AUTOCHECKBOX;
    let drop = tab | WS_VSCROLL.0;
    let list = tab | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL;
    let label = SS_CENTERIMAGE;
    let null = PCWSTR::null();
    // In tab order; a label comes just before its field, so that its
    // Alt+letter goes there.
    let children: [(u16, PCWSTR, PCWSTR, WINDOW_EX_STYLE, u32); 22] = [
        (LABEL + ID_NAME, WC_STATICW, w!("&Name:"), plain, label),
        (ID_NAME, WC_EDITW, null, edge, edit),
        (
            LABEL + ID_EXTENSION,
            WC_STATICW,
            w!("&Extension:"),
            plain,
            label,
        ),
        (ID_EXTENSION, WC_EDITW, null, edge, edit),
        (ID_HINT, WC_STATICW, HINT, plain, SS_NOPREFIX),
        (LABEL + ID_FIND, WC_STATICW, w!("&Find:"), plain, label),
        (ID_FIND, WC_EDITW, null, edge, edit),
        (
            LABEL + ID_REPLACE,
            WC_STATICW,
            w!("Replace &with:"),
            plain,
            label,
        ),
        (ID_REPLACE, WC_EDITW, null, edge, edit),
        (
            ID_REGEX,
            WC_BUTTONW,
            w!("Re&gular expression"),
            plain,
            check,
        ),
        (ID_MATCH_CASE, WC_BUTTONW, w!("&Match case"), plain, check),
        (LABEL + ID_CASE, WC_STATICW, w!("&Case:"), plain, label),
        (ID_CASE, WC_COMBOBOXW, null, plain, drop | CBS_DROPDOWNLIST),
        (LABEL + ID_PRESET, WC_STATICW, w!("&Preset:"), plain, label),
        (
            ID_PRESET,
            WC_COMBOBOXW,
            null,
            plain,
            drop | CBS_DROPDOWN | CBS_AUTOHSCROLL,
        ),
        (ID_SAVE, WC_BUTTONW, w!("&Save"), plain, tab),
        (ID_DELETE, WC_BUTTONW, w!("&Delete"), plain, tab),
        (ID_LIST, WC_LISTVIEWW, w!("Preview"), edge, list),
        (
            ID_RENAME,
            WC_BUTTONW,
            w!("&Rename"),
            plain,
            tab | BS_DEFPUSHBUTTON,
        ),
        (ID_UNDO, WC_BUTTONW, w!("&Undo last"), plain, tab),
        (ID_CLOSE, WC_BUTTONW, w!("Close"), plain, tab),
        (ID_STATUS, STATUS_CLASS, null, plain, SBARS_SIZEGRIP),
    ];
    for (id, class, text, ex, style) in children {
        // SAFETY: creates a child of the window made above.
        let made = unsafe {
            CreateWindowExW(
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
            )
        };
        match made {
            Ok(list) if id == ID_LIST => accessible::name(list, "Preview"),
            Ok(_) => {}
            Err(error) => {
                close();
                return Err(error);
            }
        }
    }
    if let Some(window) = window_of(hwnd) {
        let extended = (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as usize;
        window.send(
            ID_LIST,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            extended,
            extended as isize,
        );
        for (index, (title, width)) in COLUMNS.iter().enumerate() {
            let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
            let column = LVCOLUMNW {
                mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                fmt: LVCFMT_LEFT,
                cx: width * dpi / 96,
                pszText: windows::core::PWSTR(title.as_mut_ptr()),
                iSubItem: index as i32,
                ..Default::default()
            };
            let column = (&raw const column) as isize;
            window.send(ID_LIST, LVM_INSERTCOLUMNW, index, column);
        }
        for case in CASES {
            window.add_string(ID_CASE, case);
        }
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
        OPEN.set(None);
        // SAFETY: takes back the box stored by `create`; nothing else refers
        // to it once the userdata is cleared. Dropping it waits for a
        // running rename to stop.
        unsafe {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut Window;
            if !ptr.is_null() {
                let window = Box::from_raw(ptr);
                let _ = DeleteObject(HGDIOBJ(window.font.get().0));
            }
        }
    }
    let handled = window_of(hwnd).and_then(|window| window.handle(msg, wparam, lparam));
    // SAFETY: forwards unhandled messages to the default procedure.
    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}

/// Posts `payload` in a box, which the receiver takes over.
fn post<T>(to: HWND, message: u32, payload: T) {
    let raw = Box::into_raw(Box::new(payload));
    // SAFETY: on success the receiver owns the box; on failure it is
    // reclaimed here.
    unsafe {
        if PostMessageW(Some(to), message, WPARAM(0), LPARAM(raw as isize)).is_err() {
            drop(Box::from_raw(raw));
        }
    }
}

impl Window {
    fn handle(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => self.layout(),
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                self.on_command(id, (wparam.0 >> 16) as u32);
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
                    } else if let Some(target) = self.last_focus.get() {
                        let _ = SetFocus(Some(target));
                    }
                }
                // Whatever was in the way may have been moved meanwhile.
                if wparam.0 & 0xFFFF != 0 && self.job.borrow().is_none() {
                    self.read_folders();
                }
            }
            WM_CLOSE => self.on_command(ID_CLOSE, 0),
            WM_NOTIFY => {
                // SAFETY: WM_NOTIFY's lParam points to an NMHDR.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                if header.hwndFrom != self.control(ID_LIST) || header.code != LVN_GETDISPINFOW {
                    return None;
                }
                // SAFETY: for LVN_GETDISPINFOW lParam is an NMLVDISPINFOW
                // that the list owns for this call.
                self.fill(unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) });
            }
            WM_TIMER if wparam.0 == PREVIEW_TIMER => self.preview(),
            WM_TIMER if wparam.0 == PROGRESS_TIMER => self.show_progress(),
            WM_APP_FOLDERS => {
                // SAFETY: posted only by `read_folders`, which leaks the box
                // into lParam; ownership returns here.
                let (request, folders) = *unsafe { Box::from_raw(lparam.0 as *mut (u32, Folders)) };
                if request == self.reading.get() {
                    *self.folders.borrow_mut() = Some(folders);
                    self.preview();
                }
            }
            WM_APP_DONE => self.finished(),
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
            _ => return None,
        }
        Some(LRESULT(0))
    }

    fn on_command(&self, id: u16, code: u32) {
        let running = self.job.borrow().is_some();
        match (id, code) {
            (ID_CLOSE, _) if running => {
                if let Some(job) = &*self.job.borrow() {
                    job.cancel();
                }
            }
            (ID_CLOSE, _) => close(),
            _ if running || self.filling.get() => {}
            (ID_NAME | ID_EXTENSION | ID_FIND | ID_REPLACE, EN_CHANGE) => self.changed(),
            (ID_REGEX | ID_MATCH_CASE, 0) | (ID_CASE, CBN_SELCHANGE) => self.changed(),
            (ID_PRESET, CBN_SELCHANGE) => {
                let chosen = self.send(ID_PRESET, CB_GETCURSEL, 0, 0);
                let rules = usize::try_from(chosen)
                    .ok()
                    .and_then(|i| Some(self.presets.borrow().get(i)?.rules.clone()));
                if let Some(rules) = rules {
                    self.note.borrow_mut().clear();
                    self.set_rules(&rules);
                }
            }
            (ID_SAVE, 0) => self.save_preset(),
            (ID_DELETE, 0) => self.delete_preset(),
            (ID_RENAME, 0) => self.rename(),
            (ID_UNDO, 0) => {
                let (root, renamed) = LAST.with_borrow(Clone::clone);
                if !renamed.is_empty() {
                    self.undoing.set(true);
                    self.start(Work::undo(&renamed), root);
                }
            }
            _ => {}
        }
    }

    // ----- Preview ---------------------------------------------------------

    fn rules(&self) -> Rules {
        let case = usize::try_from(self.send(ID_CASE, CB_GETCURSEL, 0, 0)).unwrap_or(0);
        let checked = |id| self.send(id, BM_GETCHECK, 0, 0) == 1;
        Rules {
            name: self.text(ID_NAME),
            extension: self.text(ID_EXTENSION),
            find: self.text(ID_FIND),
            replace: self.text(ID_REPLACE),
            regex: checked(ID_REGEX),
            match_case: checked(ID_MATCH_CASE),
            case: Case::ALL.get(case).copied().unwrap_or_default(),
        }
    }

    fn set_rules(&self, rules: &Rules) {
        self.filling.set(true);
        self.set_text(ID_NAME, &rules.name);
        self.set_text(ID_EXTENSION, &rules.extension);
        self.set_text(ID_FIND, &rules.find);
        self.set_text(ID_REPLACE, &rules.replace);
        self.send(ID_REGEX, BM_SETCHECK, usize::from(rules.regex), 0);
        self.send(ID_MATCH_CASE, BM_SETCHECK, usize::from(rules.match_case), 0);
        self.send(ID_CASE, CB_SETCURSEL, rules.case as usize, 0);
        self.filling.set(false);
        self.preview();
    }

    fn changed(&self) {
        self.note.borrow_mut().clear();
        if self.items.borrow().len() > MANY {
            // SAFETY: a timer of this live window.
            unsafe { SetTimer(Some(self.hwnd), PREVIEW_TIMER, 150, None) };
        } else {
            self.preview();
        }
    }

    /// Makes and checks every name again and shows them.
    fn preview(&self) {
        // SAFETY: stops a timer of this live window, if it runs.
        let _ = unsafe { KillTimer(Some(self.hwnd), PREVIEW_TIMER) };
        let items = self.items.borrow();
        let names: Vec<_> = match Renamer::new(&self.rules()) {
            Ok(renamer) => items
                .iter()
                .enumerate()
                .map(|(i, item)| renamer.propose(item, i, &local_day))
                .collect(),
            Err(error) => vec![Err(error); items.len()],
        };
        let checks = rename::check(&items, &names, self.folders.borrow().as_ref());
        drop(items);
        self.names.replace(names);
        self.checks.replace(checks);
        // SAFETY: repaints a live child.
        let _ = unsafe { InvalidateRect(Some(self.control(ID_LIST)), None, false) };
        self.show_state();
    }

    /// The status line, and which buttons can be used.
    fn show_state(&self) {
        let checks = self.checks.borrow();
        let count = |wanted: fn(&Check) -> bool| checks.iter().filter(|c| wanted(c)).count();
        let ready = count(|c| *c == Check::Ready);
        let problems = count(|c| matches!(c, Check::Problem(_)));
        let waiting = count(|c| *c == Check::Waiting);
        let running = self.job.borrow().is_some();
        self.enable(
            ID_RENAME,
            !running && ready > 0 && problems == 0 && waiting == 0,
        );
        let undo = LAST.with_borrow(|(_, renamed)| !renamed.is_empty());
        self.enable(ID_UNDO, !running && undo);
        let number = |n: usize| group_digits(n as u64, &self.separator);
        let first = checks.iter().find_map(|c| match c {
            Check::Problem(text) => Some(text),
            _ => None,
        });
        let state = if let Some(first) = first {
            format!(
                "Nothing can be renamed yet. Items with a problem: {}. The first: {first}",
                number(problems)
            )
        } else if waiting > 0 {
            "Reading the folders...".to_owned()
        } else {
            format!(
                "To rename: {}. Unchanged: {}",
                number(ready),
                number(checks.len() - ready)
            )
        };
        let note = self.note.borrow();
        self.set_status(&if note.is_empty() { state } else { note.clone() });
    }

    /// Reads the folders again. Until that is done the names are checked
    /// against what was there before; Rename itself always looks again.
    fn read_folders(&self) {
        let request = self.reading.get() + 1;
        self.reading.set(request);
        let items = self.items.borrow().clone();
        let target = self.hwnd.0 as usize;
        let started = std::thread::Builder::new()
            .name("rename-folders".to_owned())
            .spawn(move || {
                let folders = rename::read_folders(&WindowsOps, &items);
                post(HWND(target as *mut _), WM_APP_FOLDERS, (request, folders));
            });
        if let Err(error) = started {
            self.warn(&format!("The folders cannot be read: {error}"));
        }
    }

    // ----- Renaming --------------------------------------------------------

    fn rename(&self) {
        // The timer may still owe the last change.
        self.preview();
        let possible = {
            let checks = self.checks.borrow();
            checks.contains(&Check::Ready)
                && checks
                    .iter()
                    .all(|c| matches!(c, Check::Ready | Check::Same))
        };
        let names: Option<Vec<String>> =
            self.names.borrow().iter().map(|n| n.clone().ok()).collect();
        if let (true, Some(names)) = (possible, names) {
            self.undoing.set(false);
            let items = self.items.borrow().clone();
            self.start(Work::new(items, names), self.root.clone());
        }
    }

    fn start(&self, work: Work, root: PathBuf) {
        let target = self.hwnd.0 as usize;
        let waker = Arc::new(move || {
            // SAFETY: posts to this window; a closed one makes it fail
            // harmlessly.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(target as *mut _)),
                    WM_APP_DONE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        });
        let ops = Arc::new(WindowsOps);
        match RenameJob::start(work, ops, transfer::records(), root, waker) {
            Ok(job) => {
                self.job.replace(Some(job));
                self.set_text(ID_CLOSE, "Stop");
                self.enable_fields(false);
                self.show_state();
                // SAFETY: a timer of this live window.
                unsafe { SetTimer(Some(self.hwnd), PROGRESS_TIMER, 200, None) };
            }
            Err(error) => self.warn(&format!("Could not start: {error}")),
        }
    }

    fn show_progress(&self) {
        if let Some(job) = &*self.job.borrow() {
            let done = group_digits(job.done() as u64, &self.separator);
            self.set_status(&format!("Renaming: {done} done. Esc stops."));
        }
    }

    fn finished(&self) {
        let Some(outcome) = self.job.borrow().as_ref().and_then(RenameJob::outcome) else {
            return;
        };
        self.job.replace(None);
        // SAFETY: stops this window's timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), PROGRESS_TIMER) };
        self.set_text(ID_CLOSE, "Close");
        self.enable_fields(true);
        let undone = self.undoing.get();
        let moved = self.take_over(&outcome, undone);
        if moved > 0 {
            let pairs: Vec<(PathBuf, PathBuf)> = outcome
                .renamed
                .iter()
                .map(|r| (r.from.clone(), r.to.clone()))
                .collect();
            post(self.main, WM_APP_RENAMED, pairs);
        }
        let number = group_digits(moved as u64, &self.separator);
        let mut note = if undone {
            format!("Old names given back: {number}.")
        } else {
            format!("Renamed: {number}. \"Undo last\" gives the old names back.")
        };
        if moved == 0 {
            "Nothing was renamed.".clone_into(&mut note);
        }
        if outcome.cancelled {
            note = format!("Stopped. {note}");
        }
        self.note.replace(note);
        // The items have other names than when these were read.
        self.folders.replace(None);
        self.read_folders();
        if outcome.is_clean() {
            // The same rules again would change the new names once more.
            self.set_rules(&Rules::default());
            self.focus(ID_NAME);
        } else {
            self.preview();
        }
        let text = outcome.text();
        if !outcome.is_clean() && !outcome.cancelled || !outcome.failed.is_empty() {
            self.warn(&text);
        }
    }

    /// Puts the new names into the list and into what Undo knows. Returns
    /// how many there are.
    fn take_over(&self, outcome: &Outcome, undone: bool) -> usize {
        let moved: HashMap<&PathBuf, &PathBuf> =
            outcome.renamed.iter().map(|r| (&r.from, &r.to)).collect();
        for item in self.items.borrow_mut().iter_mut() {
            if let Some(to) = moved.get(&item.path) {
                item.path = (*to).clone();
            }
        }
        LAST.with_borrow_mut(|(root, last)| {
            if undone {
                last.retain(|r| !moved.contains_key(&r.to));
            } else if !moved.is_empty() {
                root.clone_from(&self.root);
                last.clone_from(&outcome.renamed);
            }
        });
        moved.len()
    }

    // ----- Presets ---------------------------------------------------------

    fn fill_presets(&self, shown: &str) {
        self.send(ID_PRESET, CB_RESETCONTENT, 0, 0);
        for preset in self.presets.borrow().iter() {
            self.add_string(ID_PRESET, &preset.name);
        }
        self.set_text(ID_PRESET, shown);
    }

    fn save_preset(&self) {
        let name = self.text(ID_PRESET).trim().replace('\t', " ");
        if name.is_empty() {
            self.warn("Type a name for these rules in the Preset field, then save them.");
            self.focus(ID_PRESET);
            return;
        }
        let preset = Preset {
            name: name.clone(),
            rules: self.rules(),
        };
        {
            let mut presets = self.presets.borrow_mut();
            let same = |p: &&mut Preset| p.name.to_lowercase() == name.to_lowercase();
            match presets.iter_mut().find(same) {
                Some(old) => *old = preset,
                None => presets.push(preset),
            }
            presets.sort_by_key(|p| p.name.to_lowercase());
        }
        self.presets_changed(&name);
        self.set_status(&format!("Preset \"{name}\" saved."));
    }

    fn delete_preset(&self) {
        let name = self.text(ID_PRESET).trim().to_lowercase();
        let before = self.presets.borrow().len();
        self.presets
            .borrow_mut()
            .retain(|p| p.name.to_lowercase() != name);
        if self.presets.borrow().len() < before {
            self.presets_changed("");
            self.set_status("Preset deleted.");
        }
    }

    fn presets_changed(&self, shown: &str) {
        self.fill_presets(shown);
        post(self.main, WM_APP_PRESETS, self.presets.borrow().clone());
    }

    // ----- Window ----------------------------------------------------------

    fn control(&self, id: u16) -> HWND {
        // SAFETY: looks up a child of this live window.
        unsafe { GetDlgItem(Some(self.hwnd), i32::from(id)) }.unwrap_or_default()
    }

    fn send(&self, id: u16, message: u32, wparam: usize, lparam: isize) -> isize {
        // SAFETY: sends to a live child; whatever `lparam` points to
        // outlives the call.
        unsafe {
            SendMessageW(
                self.control(id),
                message,
                Some(WPARAM(wparam)),
                Some(LPARAM(lparam)),
            )
        }
        .0
    }

    fn add_string(&self, id: u16, text: &str) {
        let text = HSTRING::from(text);
        self.send(id, CB_ADDSTRING, 0, text.as_ptr() as isize);
    }

    fn text(&self, id: u16) -> String {
        let control = self.control(id);
        // SAFETY: reads the text of a live child into a buffer of its length.
        unsafe {
            let len = GetWindowTextLengthW(control).max(0) as usize;
            let mut buffer = vec![0u16; len + 1];
            let copied = GetWindowTextW(control, &mut buffer).max(0) as usize;
            String::from_utf16_lossy(&buffer[..copied])
        }
    }

    fn set_text(&self, id: u16, text: &str) {
        // SAFETY: sets the text of a live child.
        let _ = unsafe { SetWindowTextW(self.control(id), &HSTRING::from(text)) };
    }

    fn set_status(&self, text: &str) {
        let text = HSTRING::from(text);
        self.send(ID_STATUS, SB_SETTEXTW, 0, text.as_ptr() as isize);
    }

    fn enable(&self, id: u16, on: bool) {
        // SAFETY: enables or disables a live child.
        let _ = unsafe { EnableWindow(self.control(id), on) };
    }

    fn enable_fields(&self, on: bool) {
        if !on {
            // A disabled control keeps the focus but gets no keys.
            self.focus(ID_CLOSE);
        }
        for id in ID_NAME..=ID_DELETE {
            self.enable(id, on);
        }
    }

    fn focus(&self, id: u16) {
        let control = self.control(id);
        // SAFETY: focuses a live child and selects its text.
        let _ = unsafe { SetFocus(Some(control)) };
        if (ID_NAME..=ID_REPLACE).contains(&id) {
            self.send(id, EM_SETSEL, 0, -1);
        }
        self.last_focus.set(Some(control));
    }

    fn come_forward(&self) {
        // SAFETY: shows and raises this thread's live window.
        unsafe {
            let how = if IsIconic(self.hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOWNORMAL
            };
            let _ = ShowWindow(self.hwnd, how);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    fn warn(&self, message: &str) {
        // SAFETY: a modal message box owned by this window.
        unsafe {
            MessageBoxW(
                Some(self.hwnd),
                &HSTRING::from(message),
                w!("Multi-rename"),
                MB_OK | MB_ICONWARNING,
            );
        }
    }

    fn scale(&self, value: i32) -> i32 {
        // SAFETY: reads the DPI of this live window.
        value * unsafe { GetDpiForWindow(self.hwnd) }.max(96) as i32 / 96
    }

    fn update_font(&self) {
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: `metrics` is a correctly sized out-parameter; the font is
        // owned here and deleted when replaced or when the window goes.
        let font = unsafe {
            let _ = SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some((&raw mut metrics).cast()),
                0,
                self.scale(96) as u32,
            );
            CreateFontIndirectW(&metrics.lfMessageFont)
        };
        let fields = (ID_NAME..=ID_UNDO).chain([ID_RENAME, ID_CLOSE, ID_LIST, ID_STATUS, ID_HINT]);
        let labels = [
            ID_NAME,
            ID_EXTENSION,
            ID_FIND,
            ID_REPLACE,
            ID_CASE,
            ID_PRESET,
        ];
        for id in fields.chain(labels.map(|id| LABEL + id)) {
            self.send(id, WM_SETFONT, font.0 as usize, 1);
        }
        let old = self.font.replace(font);
        if !old.is_invalid() {
            // SAFETY: no control uses the old font any more.
            let _ = unsafe { DeleteObject(HGDIOBJ(old.0)) };
        }
        self.layout();
    }

    fn layout(&self) {
        let mut client = RECT::default();
        let mut bar = RECT::default();
        // The status bar sizes itself on WM_SIZE.
        self.send(ID_STATUS, WM_SIZE, 0, 0);
        // SAFETY: out-parameters for live windows.
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
            let _ = GetWindowRect(self.control(ID_STATUS), &mut bar);
        }
        let s = |v| self.scale(v);
        let place = |id: u16, x: i32, y: i32, w: i32, h: i32| {
            // SAFETY: moves a live child of this window.
            let _ = unsafe { MoveWindow(self.control(id), x, y, w.max(0), h.max(0), true) };
        };
        let (margin, gap, row, label) = (s(10), s(8), s(24), s(86));
        let half = (client.right - 2 * margin - gap) / 2;
        let second = margin + half + gap;
        let field = |id: u16, x: i32, y: i32, width: i32, height: i32| {
            place(LABEL + id, x, y, label, row);
            place(id, x + label, y, width - label, height);
        };
        let mut y = margin;
        field(ID_NAME, margin, y, half, row);
        field(ID_EXTENSION, second, y, half, row);
        y += row + s(4);
        place(
            ID_HINT,
            margin + label,
            y,
            client.right - 2 * margin - label,
            s(36),
        );
        y += s(36) + s(4);
        field(ID_FIND, margin, y, half, row);
        field(ID_REPLACE, second, y, half, row);
        y += row + gap;
        place(ID_REGEX, margin + label, y, s(150), row);
        place(
            ID_MATCH_CASE,
            margin + label + s(156),
            y,
            half - label - s(156),
            row,
        );
        // The height of a combo box includes its open list.
        field(ID_CASE, second, y, half, s(220));
        y += row + gap;
        let button = s(100);
        field(ID_PRESET, margin, y, half, s(260));
        place(ID_SAVE, second, y - s(1), button, s(26));
        place(ID_DELETE, second + button + gap, y - s(1), button, s(26));
        y += row + gap + s(2);
        let bottom = client.bottom - (bar.bottom - bar.top) - gap;
        let buttons = bottom - s(28);
        place(
            ID_LIST,
            margin,
            y,
            client.right - 2 * margin,
            buttons - gap - y,
        );
        for (i, id) in [ID_CLOSE, ID_UNDO, ID_RENAME].into_iter().enumerate() {
            let x = client.right - margin - button - i as i32 * (button + gap);
            place(id, x, buttons, button, s(28));
        }
    }

    fn fill(&self, info: &mut NMLVDISPINFOW) {
        let item = &mut info.item;
        if (item.mask & LVIF_TEXT).0 == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let Ok(row) = usize::try_from(item.iItem) else {
            return;
        };
        let items = self.items.borrow();
        let Some(entry) = items.get(row) else {
            return;
        };
        let text = match item.iSubItem {
            0 => {
                let name = entry.path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            1 => match self.names.borrow().get(row) {
                Some(Ok(name)) => name.clone(),
                _ => String::new(),
            },
            2 => match self.checks.borrow().get(row) {
                Some(Check::Same) => "Unchanged".to_owned(),
                Some(Check::Ready) => "OK".to_owned(),
                Some(Check::Problem(text)) => text.clone(),
                Some(Check::Waiting) | None => "...".to_owned(),
            },
            _ => entry.folder().display().to_string(),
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
