//! Ctrl+M multi-rename, arranged as in Total Commander: rules at the top,
//! below them a list of every item with its present name, its new one and
//! what is wrong with that. The list follows each change of the rules;
//! nothing is written before Start.
//!
//! The items are in the order of the panel until a column header is
//! clicked; the counter follows. Names can also come from a text file, which
//! holds until a rule is changed. Reading their folders and renaming run on other threads
//! (`ferrum_core::jobs::rename_job`), which post here when they are done. The main
//! window hears what was renamed (`WM_APP_RENAMED`) and keeps the presets
//! and what was typed (`WM_APP_PRESETS`, `WM_APP_TYPED`).
//!
//! Like the find window this one gets its dialog keys from the main message
//! loop: Enter renames, Esc stops a running rename, otherwise closes. F2 opens
//! the saved settings.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_core::jobs::rename::{
    self, Case, Check, Clock, Counter, Field, Folders, Item, Preset, Renamer, Rules, Typed,
};
use ferrum_core::jobs::rename_job::{Outcome, RenameJob, Renamed, Work};
use ferrum_core::remote::device::{self, Shown};
use ferrum_core::text::group_digits;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, CreateFontIndirectW, DeleteObject, HBRUSH, HFONT, HGDIOBJ, InvalidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, EM_GETSEL,
    EM_REPLACESEL, EM_SETSEL, HDF_SORTDOWN, HDF_SORTUP, HDI_FORMAT, HDITEMW, HDM_GETITEMW,
    HDM_SETITEMW, LVCF_FMT, LVCF_SUBITEM, LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT,
    LVCOLUMNW, LVIF_TEXT, LVM_GETHEADER, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_SETCOLUMNWIDTH,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMCOUNT, LVN_COLUMNCLICK, LVN_GETDISPINFOW,
    LVNI_FOCUSED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT,
    LVS_SHOWSELALWAYS, LVS_SINGLESEL, LVSCW_AUTOSIZE_USEHEADER, NM_CUSTOMDRAW, NMHDR, NMLISTVIEW,
    NMLVCUSTOMDRAW, NMLVDISPINFOW, UDM_SETBUDDY, UDM_SETRANGE32, UDS_ALIGNRIGHT, UDS_ARROWKEYS,
    UDS_NOTHOUSANDS, UDS_SETBUDDYINT, UPDOWN_CLASSW, WC_BUTTONW, WC_COMBOBOXW, WC_EDITW,
    WC_LISTVIEWW, WC_STATICW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, VK_F2};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CB_RESETCONTENT, CB_SETCURSEL,
    CB_SETEDITSEL, CB_SHOWDROPDOWN, CBN_EDITCHANGE, CBN_SELCHANGE, CBS_AUTOHSCROLL, CBS_DROPDOWN,
    CBS_DROPDOWNLIST, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, EN_CHANGE,
    ES_AUTOHSCROLL, ES_NUMBER, GWLP_USERDATA, GetClientRect, GetDlgItem, GetWindowLongPtrW,
    GetWindowRect, HMENU, IDC_ARROW, IsChild, IsDialogMessageW, IsIconic, KillTimer, LoadCursorW,
    MSG, MoveWindow, NONCLIENTMETRICSW, PostMessageW, RegisterClassExW, SPI_GETNONCLIENTMETRICS,
    SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DPICHANGED,
    WM_KEYDOWN, WM_KILLFOCUS, WM_NCDESTROY, WM_NOTIFY, WM_SETFONT, WM_SIZE, WM_TIMER, WNDCLASSEXW,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT, WS_OVERLAPPEDWINDOW, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::{HSTRING, PCWSTR, Result, w};

use crate::files::copy_ops::WindowsOps;
use crate::ui::accessible;
use crate::ui::dialogs::{self, MenuItem};
use crate::ui::file_dialog;
use crate::ui::format;
use crate::ui::skin;
use crate::window::find::{self, checked, get_text, set_text};
use crate::window::transfer;

/// To the main window: lParam is a `Box<Vec<(PathBuf, PathBuf)>>`, old and
/// new paths of renamed items.
pub const WM_APP_RENAMED: u32 = WM_APP + 60;
/// To the main window: lParam is a `Box<Vec<Preset>>`, all of them.
pub const WM_APP_PRESETS: u32 = WM_APP + 61;
/// To the main window: lParam is a `Box<Typed>`.
pub const WM_APP_TYPED: u32 = WM_APP + 64;
/// To the main window: the settings are to be opened, for the editor.
pub const WM_APP_SET_EDITOR: u32 = WM_APP + 65;
/// From the folder reader: lParam is a `Box<(u32, Folders)>`.
const WM_APP_FOLDERS: u32 = WM_APP + 62;
/// The rename ended.
const WM_APP_DONE: u32 = WM_APP + 63;

const CLASS: PCWSTR = w!("FerrumRename");
const STATUS_CLASS: PCWSTR = w!("msctls_statusbar32");
const SB_SETTEXTW: u32 = 0x040B;
const SBARS_SIZEGRIP: u32 = 0x0100;
const BM_SETCHECK: u32 = 0x00F1;
const BS_DEFPUSHBUTTON: u32 = 0x0001;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_GROUPBOX: u32 = 0x0007;
const SS_CENTERIMAGE: u32 = 0x0200;

const PROGRESS_TIMER: usize = 1;
/// With many items the preview waits for a pause in the typing.
const PREVIEW_TIMER: usize = 2;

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
const ID_ONCE: u16 = 112;
const ID_IN_EXTENSION: u16 = 113;
const ID_SUBSTITUTE: u16 = 114;
const ID_START: u16 = 115;
const ID_STEP: u16 = 116;
const ID_DIGITS: u16 = 117;
const ID_HELP: u16 = 118;
const ID_NAMES: u16 = 119;
const ID_REREAD: u16 = 120;
const ID_RESULTS: u16 = 121;
const ID_LIST: u16 = 130;
const ID_STATUS: u16 = 131;
/// Buttons that insert a placeholder into the mask for the name.
const ID_ADD_NAME: u16 = 140;
const ID_ADD_OTHER: u16 = 141;
const ID_ADD_DATE: u16 = 142;
const ID_ADD_RANGE: u16 = 143;
const ID_ADD_OTHER_RANGE: u16 = 144;
const ID_ADD_TIME: u16 = 145;
const ID_ADD_COUNTER: u16 = 146;
/// And for the extension.
const ID_EXT_WHOLE: u16 = 147;
const ID_EXT_RANGE: u16 = 148;
const ID_EXT_COUNTER: u16 = 149;
/// The frames, in the order of [`Window::layout`].
const ID_FRAME: u16 = 150;
const FRAMES: [PCWSTR; 6] = [
    w!("Rename mask: file name"),
    w!("Extension"),
    w!("Search && Replace"),
    w!("Upper/lowercase"),
    w!("F2 Load/save settings"),
    w!("Define counter [C]"),
];
/// The arrows beside the start and the step of the counter.
const ID_ARROWS: u16 = 160;
/// Labels: this plus the id of their field.
const LABEL: u16 = 200;
const LABELED: [u16; 5] = [ID_FIND, ID_REPLACE, ID_START, ID_STEP, ID_DIGITS];
/// Everything that is off during a rename.
const FIELDS: [std::ops::RangeInclusive<u16>; 3] = [
    ID_NAME..=ID_DELETE,
    ID_ONCE..=ID_REREAD,
    ID_ADD_NAME..=ID_EXT_COUNTER,
];

const HELP: &str = "\
Placeholders for the name and the extension

[N]  name without extension\t[E]  extension\t[A]  name with extension
[P]  parent folder\t\t[G]  folder above it
[S]  size in bytes\t\t[C]  counter, as defined at the right
[C10+5:3]  counter from 10 in steps of 5 with three digits

[N2]  second character\t[N2-5]  second to fifth\t[N2-]  from the second on
[N2,5]  five from the second on\t[N-3-]  the last three\t[N2--2]  second to last but one
The same with [E], [A], [P] and [G]; [2-5] takes them from the whole path.

Date and time of the last change
[Y] year  [y] with two digits  [M] month  [D] day  [h] hour  [m] minute  [s] second
Several can stand together: [YMD]  [hms]
[d]  date and [t]  time in the format of your country

For all that follows in the same field
[U]  capitals\t[L]  small letters\t[n]  as it was again
[F]  First Letter Of Each Word\t[f]  the Same as in English Titles

[%NAME%]  environment variable\t[[] or [[  the character [\t[]] or ]]  the character ]


Search and replace

Several texts can stand between |, each with its replacement: \u{e4}|\u{f6}|\u{fc} and ae|oe|ue
1x  only the first place found\t[E]  also in the extension
RegEx  regular expression; $1 is its first group in \"Replace with\"
Subst.  \"Replace with\" is the whole new name where the expression is found


Names from a list

The button beside the upper/lowercase choice loads names from a text file, or
opens the present new names in your editor. They hold until you change a rule.

A click on a column header sorts the list, and the counter follows.
";

const COLUMNS: [(&str, i32, bool); 7] = [
    ("Old name", 260, false),
    ("Ext.", 60, false),
    ("New name", 320, false),
    ("Size", 90, true),
    ("Date", 130, false),
    ("Location", 300, false),
    ("Problem", 200, false),
];

const CASES: [&str; 6] = [
    "Unchanged",
    "All lowercase",
    "All UPPERCASE",
    "First letter uppercase",
    "First of each word uppercase",
    "First of each word uppercase (English in Titles)",
];

/// The menu of the button "+": what it inserts, and what that is.
pub const OTHERS: [(&str, &str); 16] = [
    ("[P]", "Parent folder"),
    ("[G]", "Grandparent folder"),
    ("[A]", "Name with extension"),
    ("[E]", "Extension"),
    ("[d]", "Date (country settings)"),
    ("[t]", "Time (country settings)"),
    ("[S]", "Size"),
    ("[U]", "All characters after this position in uppercase"),
    ("[L]", "All characters after this position in lowercase"),
    (
        "[F]",
        "First letter of each word uppercase after this position",
    ),
    (
        "[f]",
        "First letter of each word uppercase after this position (English in Titles)",
    ),
    (
        "[n]",
        "All characters after this position again as in original name",
    ),
    ("[%USERNAME%]", "User name"),
    ("[[]", "Square bracket: open"),
    ("[]]", "Square bracket: close"),
    ("[y]", "Year, two digits"),
];

/// The menu of the button "#".
const RANGES: [(Field, &str); 5] = [
    (Field::Path, "Full path+name"),
    (Field::Parent, "Parent folder"),
    (Field::Grandparent, "Grandparent folder"),
    (Field::Both, "Name with extension"),
    (Field::Extension, "Extension"),
];

pub const CLOCK: Clock = Clock {
    parts: &format::to_clock,
    date: &format::short_date,
    time: &format::short_time,
};

thread_local! {
    static OPEN: Cell<Option<HWND>> = const { Cell::new(None) };
    /// What the last rename did, for Undo, also from a new window.
    static LAST: RefCell<(PathBuf, Vec<Renamed>)> =
        const { RefCell::new((PathBuf::new(), Vec::new())) };
    /// What became of each item of it.
    static RESULTS: RefCell<String> = const { RefCell::new(String::new()) };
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
    typed: RefCell<Typed>,
    /// Names from a file, in place of those the rules make.
    given: RefCell<Option<Vec<String>>>,
    /// The column the list is sorted by, and whether downward.
    sorted: Cell<Option<(usize, bool)>>,
    /// Where the caret was in the two masks, for the buttons; `None` is the
    /// end.
    carets: [Cell<Option<(u32, u32)>>; 2],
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

/// Opens the window for `items`, in place of an earlier one. While that one
/// is renaming it only comes to the front. `root` is the panel's folder.
pub fn open(
    main: HWND,
    separator: &str,
    root: PathBuf,
    items: Vec<Item>,
    (presets, typed): (Vec<Preset>, Typed),
) {
    if let Some(window) = OPEN.get().and_then(window_of) {
        if window.job.borrow().is_some() {
            window.come_forward();
            return;
        }
        close();
    }
    let count = items.len();
    let as_root = device::is_as_root(&root);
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
        typed: RefCell::new(typed),
        given: RefCell::default(),
        sorted: Cell::default(),
        carets: Default::default(),
        job: RefCell::new(None),
        undoing: Cell::new(false),
        note: RefCell::default(),
        filling: Cell::new(false),
        last_focus: Cell::new(None),
    };
    let Ok(hwnd) = create(window) else {
        return;
    };
    if as_root {
        // SAFETY: the new window of this thread, and a static text.
        let _ = unsafe { SetWindowTextW(hwnd, w!("Multi-rename as root")) };
    }
    if let Some(window) = window_of(hwnd) {
        window.send(ID_LIST, LVM_SETITEMCOUNT, count, 0);
        window.update_font();
        window.fill_presets("");
        window.fill_typed();
        window.set_rules(&Rules::default());
        window.read_folders();
        skin::dress(hwnd);
        // SAFETY: shows the new window of this thread.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWMAXIMIZED) };
        dialogs::fill_width(window.control(ID_LIST), COLUMNS.len(), &[0, 2, 5, 6]);
        window.come_forward();
        window.focus(ID_NAME);
    }
}

/// Gives the window its dialog keys; `true` means the message was handled.
pub fn translate(msg: &MSG) -> bool {
    let Some(hwnd) = OPEN.get() else {
        return false;
    };
    if msg.message == WM_KEYDOWN
        && msg.wParam.0 == usize::from(VK_F2.0)
        // SAFETY: compares windows of this thread.
        && unsafe { IsChild(hwnd, msg.hwnd) }.as_bool()
        && let Some(window) = window_of(hwnd).filter(|w| w.job.borrow().is_none())
    {
        window.focus(ID_PRESET);
        window.send(ID_PRESET, CB_SHOWDROPDOWN, 1, 0);
        return true;
    }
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
    let (width, height) = (1010 * dpi / 96, 700 * dpi / 96);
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
            // Without WS_CLIPCHILDREN: a frame does not paint what is in it.
            WS_OVERLAPPEDWINDOW,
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
    let drop = tab | WS_VSCROLL.0 | CBS_AUTOHSCROLL as u32;
    let combo = drop | CBS_DROPDOWN as u32;
    let choice = drop | CBS_DROPDOWNLIST as u32;
    let digits = edit | ES_NUMBER as u32;
    let list = tab | LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL;
    let label = SS_CENTERIMAGE;
    let start = tab | BS_DEFPUSHBUTTON;
    let arrows = UDS_ALIGNRIGHT | UDS_ARROWKEYS | UDS_NOTHOUSANDS | UDS_SETBUDDYINT;
    let null = PCWSTR::null();
    let (button, group) = (WC_BUTTONW, BS_GROUPBOX);
    // In tab order; a label comes just before its field, so that its
    // Alt+letter goes there.
    let children: [(u16, PCWSTR, PCWSTR, WINDOW_EX_STYLE, u32); 48] = [
        (ID_FRAME, button, FRAMES[0], plain, group),
        (ID_NAME, WC_COMBOBOXW, null, plain, combo),
        (ID_ADD_NAME, button, w!("[&N]  Name"), plain, tab),
        (ID_ADD_OTHER, button, w!("+"), plain, tab),
        (ID_ADD_RANGE, button, w!("[N#-#]  &Range"), plain, tab),
        (ID_ADD_OTHER_RANGE, button, w!("#"), plain, tab),
        (ID_ADD_COUNTER, button, w!("[&C]  Counter"), plain, tab),
        (ID_ADD_DATE, button, w!("[YM&D]  Date"), plain, tab),
        (ID_ADD_TIME, button, w!("[&hms]  Time"), plain, tab),
        (ID_FRAME + 1, button, FRAMES[1], plain, group),
        (ID_EXTENSION, WC_EDITW, null, edge, edit),
        (ID_EXT_WHOLE, button, w!("[&E]  Ext."), plain, tab),
        (ID_EXT_RANGE, button, w!("[E#-#]  Range"), plain, tab),
        (ID_EXT_COUNTER, button, w!("[C]  Counter"), plain, tab),
        (ID_FRAME + 2, button, FRAMES[2], plain, group),
        (
            LABEL + ID_FIND,
            WC_STATICW,
            w!("Search &for:"),
            plain,
            label,
        ),
        (ID_FIND, WC_COMBOBOXW, null, plain, combo),
        (
            LABEL + ID_REPLACE,
            WC_STATICW,
            w!("Replace &with:"),
            plain,
            label,
        ),
        (ID_REPLACE, WC_COMBOBOXW, null, plain, combo),
        (ID_MATCH_CASE, button, w!("^ &Match case"), plain, check),
        (ID_ONCE, button, w!("&1x"), plain, check),
        (ID_IN_EXTENSION, button, w!("[E]"), plain, check),
        (ID_REGEX, button, w!("Re&gEx"), plain, check),
        (ID_SUBSTITUTE, button, w!("Su&bst."), plain, check),
        (ID_FRAME + 3, button, FRAMES[3], plain, group),
        (ID_CASE, WC_COMBOBOXW, null, plain, choice),
        (ID_HELP, button, w!("?"), plain, tab),
        (ID_NAMES, button, w!("\u{2261}"), plain, tab),
        (ID_FRAME + 4, button, FRAMES[4], plain, group),
        (ID_PRESET, WC_COMBOBOXW, null, plain, combo),
        (ID_SAVE, button, w!("Sa&ve"), plain, tab),
        (ID_DELETE, button, w!("Delete"), plain, tab),
        (ID_FRAME + 5, button, FRAMES[5], plain, group),
        (LABEL + ID_START, WC_STATICW, w!("Start &at:"), plain, label),
        (ID_START, WC_EDITW, null, edge, digits),
        (ID_ARROWS, UPDOWN_CLASSW, null, plain, arrows),
        (LABEL + ID_STEP, WC_STATICW, w!("Step b&y:"), plain, label),
        (ID_STEP, WC_EDITW, null, edge, digits),
        (ID_ARROWS + 1, UPDOWN_CLASSW, null, plain, arrows),
        (LABEL + ID_DIGITS, WC_STATICW, w!("D&igits:"), plain, label),
        (ID_DIGITS, WC_COMBOBOXW, null, plain, choice),
        (ID_LIST, WC_LISTVIEWW, w!("Preview"), edge, list),
        (ID_REREAD, button, w!("\u{21BB}"), plain, tab),
        (ID_RENAME, button, w!("&Start!"), plain, start),
        (ID_UNDO, button, w!("&Undo"), plain, tab),
        (ID_RESULTS, button, w!("Resu&lt list"), plain, tab),
        (ID_CLOSE, button, w!("Close"), plain, tab),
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
            Ok(made) => {
                if let Some((_, name)) = NAMES.iter().find(|(named, _)| *named == id) {
                    accessible::name(made, name);
                }
            }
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
            let column = (&raw const column) as isize;
            window.send(ID_LIST, LVM_INSERTCOLUMNW, index, column);
        }
        for case in CASES {
            window.add_string(ID_CASE, case);
        }
        for digits in 1..=Counter::MOST_DIGITS {
            window.add_string(ID_DIGITS, &digits.to_string());
        }
        for (arrows, least) in [(ID_ARROWS, 0), (ID_ARROWS + 1, 1)] {
            window.send(arrows, UDM_SETRANGE32, least, i32::MAX as isize);
        }
        let masks = [
            dialogs::edit_of(window.control(ID_NAME)),
            window.control(ID_EXTENSION),
        ];
        for (which, mask) in masks.into_iter().enumerate() {
            // SAFETY: the subclass goes with the control, before the window's
            // data; both belong to this thread.
            let _ = unsafe { SetWindowSubclass(mask, Some(mask_proc), which, hwnd.0 as usize) };
        }
    }
    Ok(hwnd)
}

/// Said by screen readers for controls that show only a sign.
const NAMES: [(u16, &str); 14] = [
    (ID_LIST, "Preview"),
    (ID_NAME, "Rename mask: file name"),
    (ID_EXTENSION, "Rename mask: extension"),
    (ID_ADD_OTHER, "More placeholders"),
    (ID_ADD_OTHER_RANGE, "More ranges"),
    (ID_EXT_COUNTER, "Counter in the extension"),
    (ID_ONCE, "Replace only once"),
    (ID_IN_EXTENSION, "Replace in the extension too"),
    (ID_SUBSTITUTE, "Replace the whole name"),
    (ID_CASE, "Upper/lowercase"),
    (ID_HELP, "Help"),
    (ID_NAMES, "Names from a list"),
    (ID_PRESET, "Saved settings"),
    (ID_REREAD, "Read the folders again"),
];

/// Remembers the caret of a mask before a button takes the focus: a combo
/// box forgets it.
extern "system" fn mask_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    which: usize,
    owner: usize,
) -> LRESULT {
    if msg == WM_KILLFOCUS
        && let Some(window) = window_of(HWND(owner as *mut _))
    {
        let (mut from, mut to) = (0u32, 0u32);
        // SAFETY: asks a live control, with out-parameters that outlive the
        // call.
        unsafe {
            SendMessageW(
                hwnd,
                EM_GETSEL,
                Some(WPARAM((&raw mut from) as usize)),
                Some(LPARAM((&raw mut to) as isize)),
            );
        }
        // All of it is selected when Tab came here, not by choice.
        let all = from == 0 && to as usize == get_text(hwnd).encode_utf16().count();
        window.carets[which].set((!all).then_some((from, to)));
    }
    // SAFETY: forwards to the control's own procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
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
                if header.hwndFrom != self.control(ID_LIST) {
                    return None;
                }
                match header.code {
                    LVN_GETDISPINFOW => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        self.fill(unsafe { &mut *(lparam.0 as *mut NMLVDISPINFOW) });
                    }
                    NM_CUSTOMDRAW => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        let draw = unsafe { &mut *(lparam.0 as *mut NMLVCUSTOMDRAW) };
                        return Some(LRESULT(self.color(draw) as isize));
                    }
                    LVN_COLUMNCLICK if self.job.borrow().is_none() => {
                        // SAFETY: lParam is this structure of the control, valid for the call.
                        let click = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                        self.sort(click.iSubItem as usize);
                    }
                    _ => return None,
                }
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
            (ID_EXTENSION | ID_START | ID_STEP, EN_CHANGE)
            | (ID_NAME | ID_FIND | ID_REPLACE, CBN_EDITCHANGE)
            | (ID_CASE | ID_DIGITS, CBN_SELCHANGE)
            | (ID_MATCH_CASE | ID_ONCE | ID_IN_EXTENSION | ID_SUBSTITUTE, 0) => self.changed(),
            (ID_REGEX, 0) => {
                self.enable(ID_SUBSTITUTE, self.checked(ID_REGEX));
                self.changed();
            }
            // The field gets the text only later.
            (ID_NAME | ID_FIND | ID_REPLACE, CBN_SELCHANGE) => {
                if let Some(text) = self.chosen(id) {
                    self.set_text(id, &text);
                    self.changed();
                }
            }
            (ID_ADD_NAME, 0) => self.insert(ID_NAME, "[N]"),
            (ID_ADD_DATE, 0) => self.insert(ID_NAME, "[YMD]"),
            (ID_ADD_TIME, 0) => self.insert(ID_NAME, "[hms]"),
            (ID_ADD_COUNTER, 0) => self.insert(ID_NAME, "[C]"),
            (ID_ADD_RANGE, 0) => self.insert_range(ID_NAME, Field::Name),
            (ID_ADD_OTHER, 0) => self.offer_others(),
            (ID_ADD_OTHER_RANGE, 0) => self.offer_ranges(),
            (ID_EXT_WHOLE, 0) => self.insert(ID_EXTENSION, "[E]"),
            (ID_EXT_COUNTER, 0) => self.insert(ID_EXTENSION, "[C]"),
            (ID_EXT_RANGE, 0) => self.insert_range(ID_EXTENSION, Field::Extension),
            (ID_HELP, 0) => dialogs::show_text(self.hwnd, "Multi-rename: help", HELP),
            (ID_NAMES, 0) => self.offer_names(),
            (ID_REREAD, 0) => {
                self.folders.replace(None);
                self.preview();
                self.read_folders();
            }
            (ID_RESULTS, 0) => {
                let results = RESULTS.with_borrow(Clone::clone);
                dialogs::show_text(self.hwnd, "Result list", &results);
            }
            (ID_PRESET, CBN_SELCHANGE) => {
                let chosen = self.send(ID_PRESET, CB_GETCURSEL, 0, 0);
                let rules = usize::try_from(chosen)
                    .ok()
                    .and_then(|i| Some(self.presets.borrow().get(i)?.rules.clone()));
                if let Some(rules) = rules {
                    self.note.borrow_mut().clear();
                    self.given.replace(None);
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
        let digits = usize::try_from(self.send(ID_DIGITS, CB_GETCURSEL, 0, 0)).unwrap_or(0);
        // An empty field counts as 1, too many digits as the most there is.
        let number = |id| match self.text(id).trim() {
            "" => 1,
            text => text.parse().unwrap_or(u64::MAX),
        };
        Rules {
            name: self.text(ID_NAME),
            extension: self.text(ID_EXTENSION),
            find: self.text(ID_FIND),
            replace: self.text(ID_REPLACE),
            regex: self.checked(ID_REGEX),
            match_case: self.checked(ID_MATCH_CASE),
            once: self.checked(ID_ONCE),
            name_only: !self.checked(ID_IN_EXTENSION),
            substitute: self.checked(ID_SUBSTITUTE),
            case: Case::ALL.get(case).copied().unwrap_or_default(),
            counter: Counter {
                start: number(ID_START),
                step: number(ID_STEP),
                digits: digits + 1,
            },
        }
    }

    fn set_rules(&self, rules: &Rules) {
        self.filling.set(true);
        self.set_text(ID_NAME, &rules.name);
        self.set_text(ID_EXTENSION, &rules.extension);
        self.set_text(ID_FIND, &rules.find);
        self.set_text(ID_REPLACE, &rules.replace);
        self.set_text(ID_START, &rules.counter.start.to_string());
        self.set_text(ID_STEP, &rules.counter.step.to_string());
        for (id, on) in [
            (ID_REGEX, rules.regex),
            (ID_MATCH_CASE, rules.match_case),
            (ID_ONCE, rules.once),
            (ID_IN_EXTENSION, !rules.name_only),
            (ID_SUBSTITUTE, rules.substitute),
        ] {
            self.send(id, BM_SETCHECK, usize::from(on), 0);
        }
        self.enable(ID_SUBSTITUTE, rules.regex);
        self.send(ID_CASE, CB_SETCURSEL, rules.case as usize, 0);
        self.send(ID_DIGITS, CB_SETCURSEL, rules.counter.digits - 1, 0);
        self.carets.iter().for_each(|caret| caret.set(None));
        self.filling.set(false);
        self.preview();
    }

    fn changed(&self) {
        self.note.borrow_mut().clear();
        self.given.replace(None);
        if self.items.borrow().len() > ferrum_core::tuning::numbers().preview_rows as usize {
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
        let given = self.given.borrow().clone();
        let names: Vec<_> = match Renamer::new(&self.rules()) {
            _ if given.is_some() => {
                let given = items.iter().zip(given.into_iter().flatten());
                given.map(|(item, name)| item.new_name(name)).collect()
            }
            Ok(renamer) => items
                .iter()
                .enumerate()
                .map(|(i, item)| renamer.propose(item, i, CLOCK))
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
        let results = RESULTS.with_borrow(|text| !text.is_empty());
        self.enable(ID_RESULTS, !running && results);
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
        } else if ready > 0 {
            let names = if self.given.borrow().is_some() {
                " The names are from the list."
            } else {
                ""
            };
            format!(
                "To rename: {}. Unchanged: {}.{names} Press \"Start!\" to rename.",
                number(ready),
                number(checks.len() - ready)
            )
        } else {
            format!("To rename: 0. Unchanged: {}.", number(checks.len()))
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
            self.remember_typed();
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
        RESULTS.set(results(&outcome));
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
            format!("Renamed: {number}. \"Undo\" gives the old names back.")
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
            self.given.replace(None);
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

    // ----- Placeholders ----------------------------------------------------

    /// Puts `text` into a mask where the caret was.
    fn insert(&self, id: u16, text: &str) {
        let (which, edit) = match id {
            ID_NAME => (0, dialogs::edit_of(self.control(ID_NAME))),
            _ => (1, self.control(id)),
        };
        let (from, to) = self.carets[which].get().unwrap_or((u32::MAX, u32::MAX));
        let text = HSTRING::from(text);
        // SAFETY: moves the focus to a live control and changes its text; the
        // string outlives the calls.
        unsafe {
            let _ = SetFocus(Some(edit));
            let length = get_text(edit).encode_utf16().count() as u32;
            let (from, to) = (from.min(length), to.min(length));
            let send = |message, a: usize, b: isize| {
                SendMessageW(edit, message, Some(WPARAM(a)), Some(LPARAM(b)));
            };
            send(EM_SETSEL, from as usize, to as isize);
            send(EM_REPLACESEL, 1, text.as_ptr() as isize);
            let end = from as usize + text.len();
            send(EM_SETSEL, end, end as isize);
            self.carets[which].set(Some((end as u32, end as u32)));
        }
        self.changed();
    }

    /// The characters are selected in what the item under the cursor of the
    /// list has, or the first one.
    fn insert_range(&self, id: u16, field: Field) {
        let unset = usize::MAX;
        let row = self.send(ID_LIST, LVM_GETNEXTITEM, unset, LVNI_FOCUSED as isize);
        let text = {
            let items = self.items.borrow();
            let item = usize::try_from(row).ok().and_then(|row| items.get(row));
            item.or(items.first()).map(|item| item.field(field))
        };
        let range = dialogs::ask_range(self.hwnd, &text.unwrap_or_default());
        if let Some(range) = range {
            self.insert(id, &format!("[{}{range}]", field.letter()));
        }
    }

    fn offer_others(&self) {
        let lines = OTHERS.map(|(sign, what)| format!("{sign}  {what}"));
        let menu = lines.each_ref().map(|line| MenuItem::Item(line));
        let button = self.control(ID_ADD_OTHER);
        if let Some(index) = dialogs::menu_below(self.hwnd, button, &menu) {
            self.insert(ID_NAME, OTHERS[index].0);
        }
    }

    fn offer_ranges(&self) {
        let lines = RANGES.map(|(field, what)| format!("[{}#-#]  {what}", field.letter()));
        let menu = lines.each_ref().map(|line| MenuItem::Item(line));
        let button = self.control(ID_ADD_OTHER_RANGE);
        if let Some(index) = dialogs::menu_below(self.hwnd, button, &menu) {
            self.insert_range(ID_NAME, RANGES[index].0);
        }
    }

    // ----- Names from a list -----------------------------------------------

    fn offer_names(&self) {
        let menu = [
            MenuItem::Item("Load names from file..."),
            MenuItem::Item("Edit names..."),
            MenuItem::Line,
            MenuItem::Item("Configure editor..."),
        ];
        match dialogs::menu_below(self.hwnd, self.control(ID_NAMES), &menu) {
            Some(0) => {
                let title = "Load names, one on each line";
                if let Some(path) = file_dialog::ask_text_file(self.hwnd, title) {
                    self.load_names(&path);
                }
            }
            Some(1) => self.edit_names(),
            Some(3) => {
                // SAFETY: posts to the main window of this thread.
                let _ = unsafe {
                    PostMessageW(Some(self.main), WM_APP_SET_EDITOR, WPARAM(0), LPARAM(0))
                };
            }
            _ => {}
        }
    }

    fn load_names(&self, path: &Path) {
        let count = self.items.borrow().len();
        let names = std::fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| rename::read_names(&bytes, count));
        match names {
            Ok(names) => {
                self.note.borrow_mut().clear();
                self.given.replace(Some(names));
                self.preview();
            }
            Err(error) => self.warn(&format!("The names cannot be used.\n{error}")),
        }
    }

    /// Opens the new names in the editor, or the old ones where there is no
    /// new one.
    fn edit_names(&self) {
        let mut text = String::from("\u{feff}");
        for (item, name) in self.items.borrow().iter().zip(self.names.borrow().iter()) {
            let old = item.field(Field::Both);
            text.push_str(&name.as_ref().map_or(old, |name| item.readable(name)));
            text.push_str("\r\n");
        }
        let name = format!("New names {}.txt", std::process::id());
        let path = std::env::temp_dir().join(name);
        if let Err(error) = std::fs::write(&path, text) {
            return self.warn(&format!("Cannot write {}:\n{error}", path.display()));
        }
        post(self.main, find::WM_APP_EDIT, path.clone());
        let question = "The new names are in your editor, one on each line.\n\nChange them, save \
                        the file, and then press OK here to use them. Keep the number and the \
                        order of the lines.";
        let go_on = dialogs::proceed(self.hwnd, "Multi-rename", question);
        // Meanwhile the window may have been closed with the main window.
        if OPEN.get() == Some(self.hwnd) && go_on {
            self.load_names(&path);
        }
        // It was made here, for this only.
        let _ = std::fs::remove_file(&path);
    }

    // ----- Order -----------------------------------------------------------

    /// Sorts by a column, or the other way round when it is sorted by it.
    /// Names from a list stay with their items.
    fn sort(&self, column: usize) {
        let down = self.sorted.get() == Some((column, false));
        self.sorted.set(Some((column, down)));
        {
            let mut items = self.items.borrow_mut();
            let names = self.names.borrow();
            let checks = self.checks.borrow();
            let mut order: Vec<usize> = (0..items.len()).collect();
            let text = |i: usize| -> String {
                match column {
                    0 => items[i].parts().0,
                    1 => items[i].parts().1,
                    2 => names
                        .get(i)
                        .and_then(|n| n.clone().ok())
                        .unwrap_or_default(),
                    5 => items[i].folder().to_string_lossy().into_owned(),
                    6 => match checks.get(i) {
                        Some(Check::Problem(text)) => text.clone(),
                        _ => String::new(),
                    },
                    _ => String::new(),
                }
                .to_lowercase()
            };
            match column {
                3 => order.sort_by_key(|&i| items[i].size),
                4 => order.sort_by_key(|&i| items[i].modified),
                _ => order.sort_by_cached_key(|&i| text(i)),
            }
            if down {
                order.reverse();
            }
            let sorted = order.iter().map(|&i| items[i].clone()).collect();
            if let Some(given) = &mut *self.given.borrow_mut() {
                *given = order.iter().map(|&i| given[i].clone()).collect();
            }
            *items = sorted;
        }
        self.show_order();
        self.preview();
    }

    /// The arrow in the column header.
    fn show_order(&self) {
        let header = HWND(self.send(ID_LIST, LVM_GETHEADER, 0, 0) as *mut _);
        for index in 0..COLUMNS.len() {
            let mut item = HDITEMW {
                mask: HDI_FORMAT,
                ..Default::default()
            };
            // SAFETY: reads and changes a column of a live header; `item`
            // outlives the calls.
            unsafe {
                SendMessageW(
                    header,
                    HDM_GETITEMW,
                    Some(WPARAM(index)),
                    Some(LPARAM((&raw mut item) as isize)),
                );
                item.fmt.0 &= !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
                match self.sorted.get() {
                    Some((column, false)) if column == index => item.fmt.0 |= HDF_SORTUP.0,
                    Some((column, true)) if column == index => item.fmt.0 |= HDF_SORTDOWN.0,
                    _ => {}
                }
                SendMessageW(
                    header,
                    HDM_SETITEMW,
                    Some(WPARAM(index)),
                    Some(LPARAM((&raw const item) as isize)),
                );
            }
        }
    }

    // ----- Typed before ----------------------------------------------------

    fn remember_typed(&self) {
        if self.given.borrow().is_some() {
            return;
        }
        {
            let mut typed = self.typed.borrow_mut();
            Typed::remember(&mut typed.masks, &self.text(ID_NAME));
            Typed::remember(&mut typed.finds, &self.text(ID_FIND));
            Typed::remember(&mut typed.replaces, &self.text(ID_REPLACE));
        }
        self.fill_typed();
        post(self.main, WM_APP_TYPED, self.typed.borrow().clone());
    }

    fn fill_typed(&self) {
        self.filling.set(true);
        let typed = self.typed.borrow();
        for (id, list) in [
            (ID_NAME, &typed.masks),
            (ID_FIND, &typed.finds),
            (ID_REPLACE, &typed.replaces),
        ] {
            let shown = self.text(id);
            self.send(id, CB_RESETCONTENT, 0, 0);
            for text in list {
                self.add_string(id, text);
            }
            self.set_text(id, &shown);
        }
        self.filling.set(false);
    }

    /// The text of the line chosen in a drop-down list.
    fn chosen(&self, id: u16) -> Option<String> {
        let index = usize::try_from(self.send(id, CB_GETCURSEL, 0, 0)).ok()?;
        let length = usize::try_from(self.send(id, CB_GETLBTEXTLEN, index, 0)).ok()?;
        let mut buffer = vec![0u16; length + 1];
        let buffer_at = buffer.as_mut_ptr() as isize;
        let copied = usize::try_from(self.send(id, CB_GETLBTEXT, index, buffer_at)).ok()?;
        Some(String::from_utf16_lossy(&buffer[..copied]))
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

    fn checked(&self, id: u16) -> bool {
        checked(self.control(id))
    }

    fn text(&self, id: u16) -> String {
        get_text(self.control(id))
    }

    fn set_text(&self, id: u16, text: &str) {
        set_text(self.control(id), text);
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
        for id in FIELDS.into_iter().flatten() {
            self.enable(id, on);
        }
        self.enable(ID_SUBSTITUTE, on && self.checked(ID_REGEX));
    }

    fn focus(&self, id: u16) {
        let control = self.control(id);
        // SAFETY: focuses a live child and selects its text.
        let _ = unsafe { SetFocus(Some(control)) };
        if id == ID_NAME {
            // The caret at the end, for the buttons.
            let end = get_text(control).encode_utf16().count();
            self.send(id, CB_SETEDITSEL, 0, (end << 16 | end) as isize);
        }
        self.last_focus.set(Some(control));
    }

    fn come_forward(&self) {
        // SAFETY: shows and raises this thread's live window.
        unsafe {
            let how = if IsIconic(self.hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            let _ = ShowWindow(self.hwnd, how);
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    fn warn(&self, message: &str) {
        dialogs::warn(self.hwnd, "Multi-rename", message);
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
        let others = [ID_RENAME, ID_CLOSE, ID_UNDO, ID_RESULTS, ID_LIST, ID_STATUS];
        let frames = (0..FRAMES.len() as u16).map(|i| ID_FRAME + i);
        let all = FIELDS.into_iter().flatten().chain(others).chain(frames);
        for id in all.chain(LABELED.map(|id| LABEL + id)) {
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
        // The height of a combo box includes its open list. When its size
        // changes it takes a line of the list that begins like its text.
        let combo = |id: u16, x: i32, y: i32, w: i32| {
            let text = self.text(id);
            place(id, x, y, w, s(260));
            if self.text(id) != text {
                self.filling.set(true);
                self.set_text(id, &text);
                self.filling.set(false);
            }
            self.send(id, CB_SETEDITSEL, 0, 0xFFFF_0000);
        };
        let (margin, gap, row, inset) = (s(8), s(6), s(24), s(10));
        let height = s(142);
        // The frames stand beside each other, those that do not fit below.
        let widths = [s(300), s(140), s(300), s(300), s(170)];
        let mut places = [(0, 0); 5];
        let (mut x, mut y) = (margin, s(4));
        for (place, width) in places.iter_mut().zip(widths) {
            if x > margin && x + width > client.right - margin {
                x = margin;
                y += height + gap;
            }
            *place = (x, y);
            x += width + gap;
        }
        let list_top = y + height + gap;
        // The first line in a frame, and the ones below it.
        let line = |top: i32, n: i32| top + s(20) + n * s(29);
        let [name, extension, search, case, counter] = places;

        place(ID_FRAME, name.0, name.1, widths[0], height);
        let left = name.0 + inset;
        combo(ID_NAME, left, line(name.1, 0), widths[0] - 2 * inset);
        let small = s(28);
        let right = left + (widths[0] - 2 * inset + gap) / 2;
        let half = name.0 + widths[0] - inset - right;
        let beside = half - small - s(2);
        for (n, id, other) in [
            (1, ID_ADD_NAME, Some(ID_ADD_OTHER)),
            (2, ID_ADD_RANGE, Some(ID_ADD_OTHER_RANGE)),
            (3, ID_ADD_COUNTER, None),
        ] {
            let y = line(name.1, n);
            place(
                id,
                left,
                y,
                if other.is_some() { beside } else { half },
                s(26),
            );
            if let Some(other) = other {
                place(other, left + beside + s(2), y, small, s(26));
            }
        }
        place(ID_ADD_DATE, right, line(name.1, 1), half, s(26));
        place(ID_ADD_TIME, right, line(name.1, 2), half, s(26));

        place(ID_FRAME + 1, extension.0, extension.1, widths[1], height);
        let left = extension.0 + inset;
        let ids = [ID_EXTENSION, ID_EXT_WHOLE, ID_EXT_RANGE, ID_EXT_COUNTER];
        for (n, id) in ids.into_iter().enumerate() {
            let high = if n == 0 { row } else { s(26) };
            let y = line(extension.1, n as i32);
            place(id, left, y, widths[1] - 2 * inset, high);
        }

        place(ID_FRAME + 2, search.0, search.1, widths[2], height);
        let (left, label) = (search.0 + inset, s(86));
        for (n, id) in [(0, ID_FIND), (1, ID_REPLACE)] {
            let y = line(search.1, n);
            place(LABEL + id, left, y, label, row);
            combo(id, left + label, y, widths[2] - 2 * inset - label);
        }
        let y = line(search.1, 2);
        place(ID_MATCH_CASE, left, y, s(108), row);
        place(ID_ONCE, left + s(114), y, s(46), row);
        place(ID_IN_EXTENSION, left + s(166), y, s(50), row);
        let y = line(search.1, 3);
        place(ID_REGEX, left, y, s(108), row);
        place(ID_SUBSTITUTE, left + s(114), y, s(100), row);

        let upper = s(52);
        place(ID_FRAME + 3, case.0, case.1, widths[3], upper);
        let (left, wide) = (case.0 + inset, widths[3] - 2 * inset);
        let y = case.1 + s(18);
        combo(ID_CASE, left, y, wide - 2 * (small + s(2)));
        place(
            ID_HELP,
            left + wide - 2 * small - s(2),
            y - s(1),
            small,
            s(26),
        );
        place(ID_NAMES, left + wide - small, y - s(1), small, s(26));
        let top = case.1 + upper + s(4);
        place(ID_FRAME + 4, case.0, top, widths[3], height - upper - s(4));
        combo(ID_PRESET, left, top + s(20), wide);
        let half = (wide - gap) / 2;
        place(ID_SAVE, left, top + s(51), half, s(26));
        place(ID_DELETE, left + half + gap, top + s(51), half, s(26));

        place(ID_FRAME + 5, counter.0, counter.1, widths[4], height);
        let (left, label) = (counter.0 + inset, s(62));
        let wide = widths[4] - 2 * inset - label;
        for (n, id) in [(0, ID_START), (1, ID_STEP), (2, ID_DIGITS)] {
            let y = line(counter.1, n);
            place(LABEL + id, left, y, label, row);
            if id == ID_DIGITS {
                combo(id, left + label, y, wide);
                continue;
            }
            place(id, left + label, y, wide, row);
            // The arrows take their place inside the field.
            let field = self.control(id).0 as usize;
            self.send(ID_ARROWS + n as u16, UDM_SETBUDDY, field, 0);
        }

        let bottom = client.bottom - (bar.bottom - bar.top) - gap;
        let buttons = bottom - s(28);
        place(
            ID_LIST,
            margin,
            list_top,
            client.right - 2 * margin,
            buttons - gap - list_top,
        );
        // The last column takes what is left.
        let last = COLUMNS.len() - 1;
        let rest = LVSCW_AUTOSIZE_USEHEADER as isize;
        self.send(ID_LIST, LVM_SETCOLUMNWIDTH, last, rest);
        let mut x = client.right - margin;
        for (id, width) in [
            (ID_CLOSE, s(100)),
            (ID_RESULTS, s(100)),
            (ID_UNDO, s(100)),
            (ID_RENAME, s(100)),
            (ID_REREAD, s(34)),
        ] {
            x -= width;
            place(id, x, buttons, width, s(28));
            x -= gap;
        }
    }

    /// Red for names that cannot be used.
    fn color(&self, draw: &mut NMLVCUSTOMDRAW) -> u32 {
        match draw.nmcd.dwDrawStage {
            CDDS_PREPAINT if skin::palette().shade.is_some() => CDRF_NOTIFYITEMDRAW,
            CDDS_ITEMPREPAINT => {
                let checks = self.checks.borrow();
                if let Some(Check::Problem(_)) = checks.get(draw.nmcd.dwItemSpec) {
                    draw.clrText =
                        crate::app::panel_view::Palette::from_rgb(skin::colors().problem);
                }
                CDRF_DODEFAULT
            }
            _ => CDRF_DODEFAULT,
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
            0 => entry.parts().0,
            1 => entry.parts().1,
            2 => match self.names.borrow().get(row) {
                Some(Ok(name)) => entry.readable(name),
                _ => String::new(),
            },
            3 if entry.is_folder => "<DIR>".to_owned(),
            3 => group_digits(entry.size, &self.separator),
            4 => entry.modified.map(format::date_time).unwrap_or_default(),
            5 => entry.folder().shown(),
            _ => match self.checks.borrow().get(row) {
                Some(Check::Problem(text)) => text.clone(),
                Some(Check::Waiting) => "...".to_owned(),
                _ => String::new(),
            },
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

/// What became of each item, for the result list.
fn results(outcome: &Outcome) -> String {
    let mut text = String::new();
    for renamed in &outcome.renamed {
        let new = renamed.to.file_name().unwrap_or_default();
        text.push_str(&format!(
            "{}  \u{2192}  {}\n",
            renamed.from.shown(),
            device::shown_below(&new.to_string_lossy())
        ));
    }
    let problems = outcome.text();
    if !problems.is_empty() {
        text.push_str(&format!("\n{problems}\n"));
    }
    if text.is_empty() {
        text.push_str("Nothing was renamed.\n");
    }
    text
}
