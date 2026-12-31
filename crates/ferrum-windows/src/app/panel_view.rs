//! The native controls of one panel: path bar, virtual list and status line.
//!
//! The list is a `SysListView32` with `LVS_OWNERDATA`: it stores no items and
//! asks for the text of visible rows only. Sorting, cursor and marks live in
//! the core model. Marks are mirrored into the control's native selection
//! state so UI Automation and Narrator report them; the cursor is mirrored as
//! the focused item. The list's own keyboard and mouse handling is disabled
//! (see `app.rs`) so that nothing but the model changes those states.
//!
//! Drawing cues do not rely on color alone: the cursor is a filled bar in the
//! active panel and a frame in the inactive one. Folders and marked files are
//! bold; a marked folder is underlined too in high contrast.
//!
//! Thread contract: UI thread only.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use ferrum_core::remote::device;
use ferrum_core::remote::device::Shown;
use ferrum_core::tuning::{self, Colors};
use ferrum_core::{Entry, IconKind, Panel, Row, Side, SortKey, ViewChange, text};
use windows::Win32::Graphics::Gdi::{
    RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RedrawWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer, WM_SETREDRAW};

use crate::ui::accessible;
use crate::ui::dark;
use crate::ui::glyphs::{self, Shade};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW,
    EndPaint, PAINTSTRUCT, ScreenToClient, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, FillRect, FrameRect, GetDC, GetSysColor,
    GetTextExtentPoint32W, HBRUSH, HDC, HFONT, InflateRect, InvalidateRect, MapWindowPoints,
    ReleaseDC, SelectObject,
};
use windows::Win32::System::SystemServices::{
    SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_LEFTNOWORDWRAP, SS_NOPREFIX, SS_NOTIFY, SS_PATHELLIPSIS,
};
use windows::Win32::UI::Controls::{
    CDDS_ITEMPOSTPAINT, CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDIS_FOCUS, CDIS_SELECTED,
    CDRF_DODEFAULT, CDRF_NEWFONT, CDRF_NOTIFYITEMDRAW, CDRF_NOTIFYPOSTPAINT, CLR_NONE, EM_SETSEL,
    HDF_SORTDOWN, HDF_SORTUP, HDI_FORMAT, HDITEMW, HDM_GETITEMW, HDM_SETITEMW,
    HEADER_CONTROL_FORMAT_FLAGS, HIMAGELIST, I_IMAGENONE, ILD_BLEND50, ILD_TRANSPARENT,
    ImageList_DrawEx, ImageList_GetIconSize, LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_SUBITEM,
    LVCF_TEXT, LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVHITTESTINFO, LVIF_IMAGE,
    LVIF_STATE, LVIF_TEXT, LVIR_BOUNDS, LVIR_ICON, LVIR_LABEL, LVIS_CUT, LVIS_FOCUSED,
    LVIS_SELECTED, LVITEMW, LVM_DELETECOLUMN, LVM_ENSUREVISIBLE, LVM_GETCOLUMNWIDTH,
    LVM_GETCOUNTPERPAGE, LVM_GETHEADER, LVM_GETIMAGELIST, LVM_GETITEMRECT, LVM_GETITEMW,
    LVM_GETSTRINGWIDTHW, LVM_INSERTCOLUMNW, LVM_REDRAWITEMS, LVM_SETBKCOLOR, LVM_SETCALLBACKMASK,
    LVM_SETCOLUMNORDERARRAY, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETIMAGELIST,
    LVM_SETITEMCOUNT, LVM_SETITEMSTATE, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, LVM_SUBITEMHITTEST,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_OWNERDATA, LVS_REPORT, LVS_SHAREIMAGELISTS,
    LVS_SHOWSELALWAYS, LVSICF_NOSCROLL, LVSIL_SMALL, NMLVCUSTOMDRAW, NMLVDISPINFOW, TCHITTESTINFO,
    TCIF_TEXT, TCITEMW, TCM_DELETEALLITEMS, TCM_GETCURSEL, TCM_GETITEMRECT, TCM_HITTEST,
    TCM_INSERTITEMW, TCM_SETCURSEL, TCS_FOCUSNEVER, WC_BUTTONW, WC_EDITW, WC_LISTVIEWW, WC_STATICW,
    WC_TABCONTROLW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CreateWindowExW, ES_AUTOHSCROLL, GetClientRect, GetParent, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, HMENU, HWND_TOP, MoveWindow, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_GETFONT, WM_SETFONT, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_CLIENTEDGE, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::{HSTRING, PWSTR, Result, w};

/// Column titles, widths at 96 DPI, alignment and sort key, if it has one.
/// The last one is there only in a branch view.
const COLUMNS: [(&str, i32, bool, Option<SortKey>); 6] = [
    ("Name", 280, false, Some(SortKey::Name)),
    ("Ext", 60, false, Some(SortKey::Extension)),
    ("Size", 110, true, Some(SortKey::Size)),
    ("Modified", 160, false, Some(SortKey::Modified)),
    ("Attr", 52, false, None),
    ("Folder", 0, false, Some(SortKey::Folder)),
];
const FOLDER: usize = COLUMNS.len() - 1;
const EXTENSION: usize = 1;
const SIZE: usize = 2;
const MODIFIED: usize = 3;
const ATTRIBUTES: usize = 4;
/// Above this many rows, dates are taken to be as wide as they get.
const DATES_MEASURED: usize = 1000;
/// Of a list: it has waited long enough for a folder.
pub const WAIT_TIMER: usize = 0xF405;

pub fn column_sort_key(column: i32) -> Option<SortKey> {
    usize::try_from(column)
        .ok()
        .and_then(|c| COLUMNS.get(c))
        .and_then(|c| c.3)
}

/// Control ids: path bar, list and status per side.
pub fn control_id(side: Side, part: u16) -> u16 {
    100 + part * 10 + side.index() as u16
}

/// Fonts and colors shared by both panels.
#[derive(Debug)]
pub struct Theme {
    /// Of everything but the lists: what Windows uses for messages.
    pub font: HFONT,
    /// Of the lists: monospaced, so that sizes, dates and names line up.
    pub list: HFONT,
    pub list_bold: HFONT,
    pub list_underlined: HFONT,
    /// Height of the path bar and status line in pixels.
    pub bar_height: i32,
    pub palette: Palette,
    /// Text colors by lower-case extension. Ignored in high contrast.
    pub extension_colors: HashMap<String, COLORREF>,
    /// Of files with other extensions.
    pub other_color: COLORREF,
    /// Solid brushes: the cursor, inactive path bars, status lines, the ground
    /// of the lists and text fields, and the active path bar.
    /// Deleted with the theme.
    pub brushes: [HBRUSH; 5],
}

/// Colors for one look of the panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Which colors the file types have; none in high contrast.
    pub shade: Option<Shade>,
    pub window: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    pub cursor: COLORREF,
    pub cursor_text: COLORREF,
    /// Marked names under the cursor.
    pub cursor_mark: COLORREF,
    pub mark: COLORREF,
    /// The path of the active panel, like the tab that is shown.
    pub bar_active: COLORREF,
    pub bar_active_text: COLORREF,
    pub bar: COLORREF,
    pub bar_text: COLORREF,
    /// Questions that need a thought, and those about what cannot be undone.
    pub warning: COLORREF,
    pub danger: COLORREF,
    /// Frames and lines.
    pub line: COLORREF,
}

impl Palette {
    /// The colors of the contrast theme that is set in Windows.
    pub fn high_contrast() -> Self {
        Self {
            shade: None,
            window: sys_color(COLOR_WINDOW),
            text: sys_color(COLOR_WINDOWTEXT),
            dim: sys_color(COLOR_GRAYTEXT),
            cursor: sys_color(COLOR_HIGHLIGHT),
            cursor_text: sys_color(COLOR_HIGHLIGHTTEXT),
            cursor_mark: sys_color(COLOR_HIGHLIGHTTEXT),
            mark: sys_color(COLOR_HOTLIGHT),
            bar_active: sys_color(COLOR_HIGHLIGHT),
            bar_active_text: sys_color(COLOR_HIGHLIGHTTEXT),
            bar: sys_color(COLOR_BTNFACE),
            bar_text: sys_color(COLOR_BTNTEXT),
            warning: sys_color(COLOR_BTNTEXT),
            danger: sys_color(COLOR_BTNTEXT),
            line: sys_color(COLOR_BTNTEXT),
        }
    }

    /// Black on a very light grey, with DOS Navigator's cursor: black on cyan.
    pub fn light() -> Self {
        Self::of(Shade::Light)
    }

    /// White and grey on near black, with yellow marks and black on teal for
    /// the cursor.
    pub fn dark() -> Self {
        Self::of(Shade::Dark)
    }

    fn of(shade: Shade) -> Self {
        let colors: &Colors = &tuning::get().colors[shade as usize];
        let rgb = Self::from_rgb;
        Self {
            shade: Some(shade),
            window: rgb(colors.ground),
            text: rgb(colors.text),
            dim: rgb(colors.hidden),
            cursor: rgb(colors.cursor),
            cursor_text: rgb(colors.cursor_text),
            cursor_mark: rgb(colors.cursor_marked),
            mark: rgb(colors.marked),
            bar_active: rgb(colors.path),
            bar_active_text: rgb(colors.path_text),
            bar: rgb(colors.bar),
            bar_text: rgb(colors.bar_text),
            warning: rgb(colors.warning),
            danger: rgb(colors.danger),
            line: rgb(colors.line),
        }
    }

    pub fn is_dark(&self) -> bool {
        self.shade == Some(Shade::Dark)
    }

    pub fn from_rgb(value: u32) -> COLORREF {
        COLORREF((value >> 16) & 0xFF | value & 0xFF00 | (value & 0xFF) << 16)
    }
}

impl Theme {
    fn text_color(&self, entry: &Entry, marked: bool, dim: bool) -> COLORREF {
        if marked {
            return self.palette.mark;
        }
        if dim {
            return self.palette.dim;
        }
        match self.palette.shade {
            Some(_) if !entry.is_dir() => self
                .extension_colors
                .get(entry.sort_ext())
                .copied()
                .unwrap_or(self.other_color),
            _ => self.palette.text,
        }
    }

    fn row_font(&self, folder: bool, marked: bool) -> HFONT {
        match (folder, marked) {
            // Where colors say little, bold alone would not tell them apart.
            (true, true) if self.palette.shade.is_none() => self.list_underlined,
            (false, false) => self.list,
            _ => self.list_bold,
        }
    }
}

fn sys_color(index: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX) -> COLORREF {
    // SAFETY: reads a system color; no preconditions.
    COLORREF(unsafe { GetSysColor(index) })
}

fn send(hwnd: HWND, msg: u32, wparam: usize, lparam: isize) -> LRESULT {
    // SAFETY: `hwnd` is a live child window owned by this thread; callers pass
    // parameters valid for `msg`.
    unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }
}

/// How names look in the list.
#[derive(Debug, Clone, Copy, Default)]
pub struct NameLook {
    /// With their extension.
    pub full: bool,
    /// Folders as `[name]`.
    pub brackets: bool,
}

#[derive(Debug)]
pub struct PanelView {
    pub side: Side,
    pub path: HWND,
    pub list: HWND,
    pub status: HWND,
    /// The inline prompt (quick filter, mark by mask) that takes the status
    /// line's place while open. The label names the edit for screen
    /// readers.
    pub prompt_label: HWND,
    pub prompt: HWND,
    /// While the prompt is over a name in the list: where it belongs.
    prompt_home: Cell<Option<RECT>>,
    /// Edits the location in place of the path bar (Ctrl+L, or a click).
    pub path_edit: HWND,
    /// Shows the drive and opens the list of drives.
    pub drive: HWND,
    /// The drive's name and free space.
    pub space: HWND,
    /// Beside it on a server: disconnects.
    pub leave: HWND,
    leave_shown: Cell<bool>,
    /// Where the space and that button are: left, width and height.
    drive_row: Cell<(i32, i32, i32)>,
    /// The tab strip above the path bar, shown while either panel has more
    /// than one tab. It never takes focus: tabs are switched by keyboard
    /// through the model.
    pub tabs: HWND,
    tabs_shown: Cell<bool>,
    /// The quick view of the other panel, in place of list and status line.
    cover: Cell<Option<HWND>>,
    /// What the strip shows, to draw it in the Dark theme.
    tab_labels: RefCell<Vec<String>>,
    /// The folder column is there.
    branch: Cell<bool>,
    /// Extensions are shown with the names.
    names: Cell<NameLook>,
    /// The columns are as wide as what is in them.
    fit_columns: Cell<bool>,
    /// Set while the attributes are wider than the user's width, as on a server.
    wide_rights: Cell<bool>,
    /// The list keeps what it showed until the next folder is read.
    waiting: Cell<bool>,
    /// The user's widths of the fixed columns at 96 DPI. Behind the ones in
    /// the list unless an option sets those.
    widths: RefCell<Vec<i32>>,
}

impl PanelView {
    pub fn create(parent: HWND, instance: HINSTANCE, side: Side, dpi: u32) -> Result<Self> {
        let child = |class, ex: WINDOW_EX_STYLE, style: u32, part: u16| -> Result<HWND> {
            // SAFETY: `parent` is a live window; class names are static; the
            // control id is passed in the menu slot as required for children.
            unsafe {
                CreateWindowExW(
                    ex,
                    class,
                    None,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                    0,
                    0,
                    0,
                    0,
                    Some(parent),
                    Some(HMENU(usize::from(control_id(side, part)) as *mut _)),
                    Some(instance),
                    None,
                )
            }
        };
        let path = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_PATHELLIPSIS.0 | SS_CENTERIMAGE.0 | SS_NOTIFY.0,
            0,
        )?;
        let list = child(
            WC_LISTVIEWW,
            WS_EX_CLIENTEDGE,
            WS_TABSTOP.0
                | WS_CLIPSIBLINGS.0
                | LVS_REPORT
                | LVS_OWNERDATA
                | LVS_SHOWSELALWAYS
                | LVS_SHAREIMAGELISTS,
            1,
        )?;
        let status = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_LEFTNOWORDWRAP.0 | SS_CENTERIMAGE.0,
            2,
        )?;
        let prompt_label = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_LEFTNOWORDWRAP.0 | SS_CENTERIMAGE.0,
            3,
        )?;
        let prompt = child(
            WC_EDITW,
            WS_EX_CLIENTEDGE,
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
            4,
        )?;
        let path_edit = child(
            WC_EDITW,
            WINDOW_EX_STYLE::default(),
            WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
            5,
        )?;
        let tabs = child(
            WC_TABCONTROLW,
            WINDOW_EX_STYLE::default(),
            TCS_FOCUSNEVER,
            6,
        )?;
        let drive = child(
            WC_BUTTONW,
            WINDOW_EX_STYLE::default(),
            BS_PUSHBUTTON as u32,
            7,
        )?;
        let space = child(
            WC_STATICW,
            WINDOW_EX_STYLE::default(),
            SS_NOPREFIX.0 | SS_ENDELLIPSIS.0 | SS_CENTERIMAGE.0,
            8,
        )?;
        let leave = child(
            WC_BUTTONW,
            WINDOW_EX_STYLE::default(),
            BS_PUSHBUTTON as u32,
            10,
        )?;
        // SAFETY: names a live control.
        let _ = unsafe { SetWindowTextW(leave, w!("Disconnect")) };
        accessible::name(path_edit, "Path");
        for hidden in [prompt_label, prompt, path_edit, tabs, leave] {
            // SAFETY: hides a live child window until the prompt opens.
            let _ = unsafe { ShowWindow(hidden, SW_HIDE) };
        }

        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
        send(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            extended as usize,
            extended as isize,
        );
        for (index, column) in COLUMNS.iter().enumerate().take(FOLDER) {
            insert_column(list, index, column.1 * dpi as i32 / 96);
        }
        Ok(Self {
            side,
            path,
            list,
            status,
            prompt_label,
            prompt,
            prompt_home: Cell::new(None),
            path_edit,
            drive,
            space,
            leave,
            leave_shown: Cell::new(false),
            drive_row: Cell::default(),
            tabs,
            tabs_shown: Cell::new(false),
            cover: Cell::new(None),
            tab_labels: RefCell::default(),
            branch: Cell::new(false),
            names: Cell::default(),
            fit_columns: Cell::new(false),
            wide_rights: Cell::new(false),
            waiting: Cell::new(false),
            widths: RefCell::new(COLUMNS[1..FOLDER].iter().map(|c| c.1).collect()),
        })
    }

    /// `list` for the rows of the list, `font` for everything else.
    pub fn set_fonts(&self, font: HFONT, list: HFONT) {
        // The list hands its font on to the column header.
        send(self.list, WM_SETFONT, list.0 as usize, 1);
        for hwnd in [
            self.path,
            self.header(),
            self.status,
            self.prompt_label,
            self.prompt,
            self.path_edit,
            self.drive,
            self.space,
            self.leave,
            self.tabs,
        ] {
            send(hwnd, WM_SETFONT, font.0 as usize, 1);
        }
    }

    pub fn layout(&self, x: i32, width: i32, height: i32, bar: i32) {
        let drives = bar * tuning::numbers().drive_row_percent as i32 / 100;
        let tabs = if self.tabs_shown.get() { bar } else { 0 };
        let top = drives + tabs;
        let button = (bar * 3 / 2).min(width);
        let beside = button + bar / 4;
        let list_height = (height - top - 2 * bar).max(0);
        let list_top = top + bar;
        let status_top = list_top + list_height;
        // SAFETY: moves live child windows of this thread.
        unsafe {
            let _ = MoveWindow(self.drive, x, 0, button, drives, true);
            let _ = MoveWindow(self.tabs, x, drives, width, tabs, true);
            let _ = MoveWindow(self.path, x, top, width, bar, true);
            let _ = MoveWindow(self.path_edit, x, top, width, bar, true);
            let _ = MoveWindow(self.list, x, list_top, width, list_height, true);
            let _ = MoveWindow(self.status, x, status_top, width, bar, true);
            if let Some(cover) = self.cover.get() {
                let _ = MoveWindow(cover, x, list_top, width, list_height + bar, true);
            }
            // The prompt shares the status row: a label, then the edit.
            let label = (width / 4).min(bar * 4);
            let _ = MoveWindow(self.prompt_label, x, status_top, label, bar, true);
            let home = RECT {
                left: x + label,
                top: status_top,
                right: x + width.max(label),
                bottom: status_top + bar,
            };
            if self.prompt_home.get().is_some() {
                self.prompt_home.set(Some(home));
            } else {
                move_to(self.prompt, &home);
            }
        }
        self.drive_row
            .set((x + beside, (width - beside).max(0), drives));
        self.place_space();
        self.fit_name_column();
    }

    /// Puts the button right after the text beside it.
    fn place_space(&self) {
        let (left, width, height) = self.drive_row.get();
        let wide = |control: HWND| text_width(control, &window_text(control));
        let button = match self.leave_shown.get() {
            true => (wide(self.leave) + height).min(width),
            false => 0,
        };
        let space = match button {
            0 => width,
            _ => (wide(self.space) + height / 2).min(width - button),
        };
        // SAFETY: moves live child windows of this thread.
        unsafe {
            let _ = MoveWindow(self.space, left, 0, space, height, true);
            let _ = MoveWindow(self.leave, left + space, 0, button, height, true);
            // What was drawn already may have been shortened.
            let _ = InvalidateRect(Some(self.space), None, true);
        }
    }

    fn columns(&self) -> usize {
        if self.branch.get() {
            COLUMNS.len()
        } else {
            FOLDER
        }
    }

    /// Adds or removes the folder column.
    fn set_branch(&self, on: bool) {
        if self.branch.replace(on) == on {
            return;
        }
        if on {
            // Half of what the name had, shown after the extension.
            let width = send(self.list, LVM_GETCOLUMNWIDTH, 0, 0).0 as i32 / 2;
            insert_column(self.list, FOLDER, width);
            let order = [0, 1, FOLDER as i32, 2, 3, 4];
            send(
                self.list,
                LVM_SETCOLUMNORDERARRAY,
                order.len(),
                order.as_ptr() as isize,
            );
        } else {
            send(self.list, LVM_DELETECOLUMN, FOLDER, 0);
        }
        self.fit_name_column();
    }

    /// Gives the name column whatever width the other columns leave, so the
    /// list never needs a horizontal scroll bar at its default widths.
    fn fit_name_column(&self) {
        let mut client = RECT::default();
        // SAFETY: `self.list` is live; `client` is a valid out-parameter.
        if unsafe { GetClientRect(self.list, &mut client) }.is_err() {
            return;
        }
        let others: i32 = (1..self.columns())
            .map(|column| send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32)
            .sum();
        // SAFETY: reads the DPI of a live window.
        let minimum = 80 * unsafe { GetDpiForWindow(self.list) } as i32 / 96;
        let width = (client.right - others).max(minimum);
        if send(self.list, LVM_GETCOLUMNWIDTH, 0, 0).0 as i32 != width {
            send(self.list, LVM_SETCOLUMNWIDTH, 0, width as isize);
        }
    }

    fn header(&self) -> HWND {
        HWND(send(self.list, LVM_GETHEADER, 0, 0).0 as *mut _)
    }

    /// Colors the list itself: the ground under and beyond the rows.
    pub fn apply_palette(&self, palette: &Palette) {
        dark::control(self.list, palette.is_dark());
        dark::header(self.header(), palette.is_dark());
        send(self.list, LVM_SETBKCOLOR, 0, palette.window.0 as isize);
        send(self.list, LVM_SETTEXTBKCOLOR, 0, palette.window.0 as isize);
        send(self.list, LVM_SETTEXTCOLOR, 0, palette.text.0 as isize);
        // SAFETY: repaints a live control.
        let _ = unsafe { InvalidateRect(Some(self.list), None, true) };
    }

    /// Shows the drive's letter, or that the panel is on a share, and what
    /// is known of its space.
    pub fn set_drive(&self, root: &str, space: &str) {
        let name = match root.strip_suffix(":\\") {
            Some(letter) => letter,
            None if root.is_empty() => "",
            None if device::is_web(root.as_ref()) => "DAV",
            None if device::is_s3(root.as_ref()) => "S3",
            None if device::is_container(root.as_ref()) => "CT",
            None if device::is_server(root.as_ref()) => "SSH",
            None if device::is_on(root.as_ref()) => "USB",
            None => "\\\\",
        };
        let label = HSTRING::from(format!("{name} \u{25BE}"));
        let space = &match device::is_as_root(root.as_ref()) {
            true => format!("AS ROOT  {space}"),
            false => space.to_owned(),
        };
        // SAFETY: both are live controls.
        unsafe {
            let _ = SetWindowTextW(self.drive, &label);
            let _ = SetWindowTextW(self.space, &HSTRING::from(space));
        }
        accessible::name(self.drive, &format!("Drive {name}"));
        let on_server = device::is_server(root.as_ref());
        if self.leave_shown.replace(on_server) != on_server {
            let show = if on_server { SW_SHOW } else { SW_HIDE };
            // SAFETY: shows or hides a live control.
            let _ = unsafe { ShowWindow(self.leave, show) };
        }
        self.place_space();
    }

    /// Shows the tab labels with `active` selected.
    pub fn set_tabs(&self, labels: &[String], active: usize) {
        labels.clone_into(&mut self.tab_labels.borrow_mut());
        send(self.tabs, TCM_DELETEALLITEMS, 0, 0);
        for (index, label) in labels.iter().enumerate() {
            // Ampersands would turn into mnemonics.
            let mut text: Vec<u16> = label.replace('&', "&&").encode_utf16().chain([0]).collect();
            let item = TCITEMW {
                mask: TCIF_TEXT,
                pszText: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            send(
                self.tabs,
                TCM_INSERTITEMW,
                index,
                (&raw const item) as isize,
            );
        }
        send(self.tabs, TCM_SETCURSEL, active, 0);
    }

    /// Shows or hides the tab strip. Returns true when that is a change, so
    /// the panel needs a new layout.
    pub fn show_tabs(&self, show: bool) -> bool {
        if show == self.tabs_shown.replace(show) {
            return false;
        }
        // SAFETY: shows or hides a live child window.
        let _ = unsafe { ShowWindow(self.tabs, if show { SW_SHOW } else { SW_HIDE }) };
        true
    }

    /// Paints the tab strip in the colors of the theme, but in high contrast.
    pub fn paint_tabs(&self, theme: &Theme) {
        let selected = self.selected_tab();
        // SAFETY: paints a live window of this thread between BeginPaint and
        // EndPaint; font and brushes are owned by the theme.
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.tabs, &mut paint);
            let mut client = RECT::default();
            let _ = GetClientRect(self.tabs, &mut client);
            FillRect(hdc, &client, theme.brushes[1]);
            let font = SelectObject(hdc, theme.font.into());
            SetBkMode(hdc, TRANSPARENT);
            for (index, label) in self.tab_labels.borrow().iter().enumerate() {
                let mut tab = RECT::default();
                send(self.tabs, TCM_GETITEMRECT, index, (&raw mut tab) as isize);
                (tab.top, tab.bottom) = (client.top, client.bottom);
                let shown = selected == Some(index);
                if shown {
                    FillRect(hdc, &tab, theme.brushes[3]);
                } else {
                    // A line between it and the next one.
                    let edge = RECT {
                        left: tab.right - 1,
                        top: tab.top + 4,
                        bottom: tab.bottom - 4,
                        ..tab
                    };
                    FillRect(hdc, &edge, theme.brushes[3]);
                }
                SetTextColor(
                    hdc,
                    if shown {
                        theme.palette.text
                    } else {
                        theme.palette.bar_text
                    },
                );
                let mut text: Vec<u16> = label.encode_utf16().collect();
                let how = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
                DrawTextW(hdc, &mut text, &mut tab, how);
            }
            SelectObject(hdc, font);
            let _ = EndPaint(self.tabs, &paint);
        }
    }

    /// The tab under a point on the screen.
    pub fn tab_at(&self, mut point: POINT) -> Option<usize> {
        // SAFETY: `point` is a valid in-out parameter for a live window.
        let _ = unsafe { ScreenToClient(self.tabs, &mut point) };
        let mut hit = TCHITTESTINFO {
            pt: point,
            ..Default::default()
        };
        usize::try_from(send(self.tabs, TCM_HITTEST, 0, (&raw mut hit) as isize).0).ok()
    }

    /// Where a tab that is dragged from `index` goes when the pointer is at
    /// `point`: past the middle of others, so that it stays under it.
    pub fn tab_drop(&self, index: usize, mut point: POINT) -> usize {
        // SAFETY: `point` is a valid in-out parameter for a live window.
        let _ = unsafe { ScreenToClient(self.tabs, &mut point) };
        let place = |index: usize| {
            let mut at = RECT::default();
            send(self.tabs, TCM_GETITEMRECT, index, (&raw mut at) as isize);
            at
        };
        let own = place(index);
        let width = own.right - own.left;
        let count = self.tab_labels.borrow().len();
        // Only where it is under the pointer afterwards: tabs differ in width.
        let right = (index + 1..count).rfind(|&i| point.x >= place(i).right - width);
        let left = (0..index).find(|&i| point.x < place(i).left + width);
        right.or(left).unwrap_or(index)
    }

    /// The tab a click selected.
    pub fn selected_tab(&self) -> Option<usize> {
        usize::try_from(send(self.tabs, TCM_GETCURSEL, 0, 0).0).ok()
    }

    /// The user's widths of the fixed columns (all but the name), at 96 DPI.
    pub fn column_widths(&self, dpi: u32) -> Vec<i32> {
        let mut widths = self.widths.borrow().clone();
        for (column, width) in (1..).zip(&mut widths) {
            let differs = (self.names.get().full && column == EXTENSION)
                || (self.wide_rights.get() && column == ATTRIBUTES);
            if !self.fit_columns.get() && !differs {
                let live = send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32;
                *width = live * 96 / dpi.max(1) as i32;
            }
        }
        widths
    }

    /// Restores saved fixed-column widths (at 96 DPI). There may be fewer
    /// than there are columns now: the last ones then keep theirs.
    pub fn set_column_widths(&self, saved: &[i32], dpi: u32) {
        if saved.len() < ATTRIBUTES - 1 || saved.len() > FOLDER - 1 {
            return;
        }
        self.widths.borrow_mut()[..saved.len()].copy_from_slice(saved);
        self.restore_widths(dpi);
    }

    fn restore_widths(&self, dpi: u32) {
        if self.fit_columns.get() {
            return;
        }
        for (column, width) in (1..).zip(self.widths.borrow().iter()) {
            let scaled = if self.names.get().full && column == EXTENSION {
                self.cell_width(COLUMNS[EXTENSION].0)
            } else {
                width * dpi as i32 / 96
            };
            send(self.list, LVM_SETCOLUMNWIDTH, column, scaled as isize);
        }
        self.wide_rights.set(false);
        self.fit_name_column();
    }

    /// Permissions and owners on a server need more room than the letters
    /// for attributes elsewhere. The user's width comes back after that.
    fn widen_for_rights(&self, panel: &Panel) {
        if self.fit_columns.get() {
            return;
        }
        let mut longest = String::new();
        for row in 0..panel.row_count() {
            if let Some(Row::Entry { entry, .. }) = panel.row(row)
                && entry.rights().is_some()
            {
                let text = entry.attributes_text();
                if text.chars().count() > longest.chars().count() {
                    longest = text;
                }
            }
        }
        // An empty folder on a server keeps what the last one needed.
        let on_server = panel.location().is_some_and(device::is_server);
        if longest.is_empty() && (on_server || !self.wide_rights.get()) {
            return;
        }
        // SAFETY: reads the DPI of a live window.
        let dpi = unsafe { GetDpiForWindow(self.list) };
        let widths = self.column_widths(dpi);
        let usual = widths[ATTRIBUTES - 1] * dpi as i32 / 96;
        *self.widths.borrow_mut() = widths;
        let width = match longest.is_empty() {
            true => usual,
            false => usual.max(self.cell_width(&longest)),
        };
        self.wide_rights.set(!longest.is_empty());
        send(self.list, LVM_SETCOLUMNWIDTH, ATTRIBUTES, width as isize);
        self.fit_name_column();
    }

    /// Extensions are next to the names, so no line belongs between them.
    pub fn joins_extension(&self) -> bool {
        self.names.get().full
    }

    /// How names are shown, and whether columns follow their content.
    pub fn set_column_options(&self, names: NameLook, fit: bool, panel: &Panel, separator: &str) {
        // SAFETY: reads the DPI of a live window.
        let dpi = unsafe { GetDpiForWindow(self.list) };
        let widths = self.column_widths(dpi);
        *self.widths.borrow_mut() = widths;
        self.names.set(names);
        self.fit_columns.set(fit);
        self.restore_widths(dpi);
        self.fit_to_content(panel, separator);
        self.widen_for_rights(panel);
        // SAFETY: repaints a live control.
        let _ = unsafe { InvalidateRect(Some(self.list), None, true) };
    }

    /// How wide a column must be for `text`, with some space beside it.
    fn cell_width(&self, text: &str) -> i32 {
        let text = HSTRING::from(text);
        let width = send(self.list, LVM_GETSTRINGWIDTHW, 0, text.as_ptr() as isize).0 as i32;
        // SAFETY: reads the DPI of a live window.
        width + 18 * unsafe { GetDpiForWindow(self.list) } as i32 / 96
    }

    /// Makes each fixed column as wide as the longest text in it; the name
    /// gets the rest. The font is monospaced, so the longest is the widest.
    fn fit_to_content(&self, panel: &Panel, separator: &str) {
        if !self.fit_columns.get() {
            return;
        }
        let mut longest = COLUMNS.map(|column| column.0.to_owned());
        let grow = |longest: &mut String, text: String| {
            if text.chars().count() > longest.chars().count() {
                *longest = text;
            }
        };
        let rows = panel.row_count();
        let (mut largest, mut extension) = (0, "");
        let mut extension_length = 0;
        let mut folders = false;
        for row in 0..rows {
            let Some(Row::Entry { entry, .. }) = panel.row(row) else {
                folders = true;
                continue;
            };
            folders |= entry.is_dir();
            largest = largest.max(entry.size());
            if entry.rights().is_some() {
                grow(&mut longest[ATTRIBUTES], entry.attributes_text());
            }
            let length = entry.sort_ext().chars().count();
            if length > extension_length {
                (extension, extension_length) = (entry.sort_ext(), length);
            }
            if rows <= DATES_MEASURED {
                let text = cell_text(panel, row, MODIFIED as i32, separator, NameLook::default());
                grow(&mut longest[MODIFIED], text);
            }
        }
        if !self.names.get().full {
            grow(&mut longest[EXTENSION], extension.to_owned());
        }
        if folders {
            grow(&mut longest[SIZE], "<LINK>".to_owned());
        }
        grow(&mut longest[SIZE], text::group_digits(largest, separator));
        if rows > DATES_MEASURED {
            // Two digits everywhere, before and after noon.
            for hours in [10, 22] {
                let day = std::time::Duration::from_secs(86_400 * 20_082 + 3_600 * hours);
                let text = crate::ui::format::date_time(std::time::UNIX_EPOCH + day);
                grow(&mut longest[MODIFIED], text);
            }
        }
        for (column, text) in longest.iter().enumerate().take(FOLDER).skip(1) {
            let width = self.cell_width(text);
            if send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32 != width {
                send(self.list, LVM_SETCOLUMNWIDTH, column, width as isize);
            }
        }
        self.fit_name_column();
    }

    /// Scales the fixed columns when the window moves to a monitor with
    /// another DPI; the name column is refitted on the next layout.
    pub fn rescale_columns(&self, old_dpi: u32, new_dpi: u32) {
        for column in 1..self.columns() {
            let width = send(self.list, LVM_GETCOLUMNWIDTH, column, 0).0 as i32;
            let scaled = width * new_dpi as i32 / old_dpi.max(1) as i32;
            send(self.list, LVM_SETCOLUMNWIDTH, column, scaled as isize);
        }
    }

    /// Rows a Page Up/Down moves: one less than a full page, so one row of
    /// context stays visible.
    pub fn page_rows(&self) -> usize {
        let per_page = send(self.list, LVM_GETCOUNTPERPAGE, 0, 0).0;
        usize::try_from(per_page - 1).unwrap_or(1).max(1)
    }

    /// Row under a point in list client coordinates.
    /// Where a keyboard-opened menu for `row` appears, in screen
    /// coordinates: under the row's name, or the list's corner when the row
    /// is scrolled out of view.
    pub fn menu_point(&self, row: usize) -> POINT {
        // LVIR_LABEL: the name cell.
        let mut rect = RECT {
            left: 2,
            ..Default::default()
        };
        send(self.list, LVM_GETITEMRECT, row, (&raw mut rect) as isize);
        let mut client = RECT::default();
        // SAFETY: `client` is a valid out-parameter for a live list.
        let _ = unsafe { GetClientRect(self.list, &mut client) };
        let mut point = if rect.bottom > client.top && rect.top < client.bottom {
            POINT {
                x: rect.left + (rect.bottom - rect.top),
                y: rect.bottom,
            }
        } else {
            POINT::default()
        };
        // SAFETY: converts a point of a live list to screen coordinates.
        let _ = unsafe { ClientToScreen(self.list, &mut point) };
        point
    }

    pub fn hit_row(&self, x: i32, y: i32) -> Option<usize> {
        let mut info = LVHITTESTINFO {
            pt: POINT { x, y },
            ..Default::default()
        };
        send(self.list, LVM_SUBITEMHITTEST, 0, (&raw mut info) as isize);
        usize::try_from(info.iItem).ok()
    }

    /// The row whose name is at a point.
    pub fn hit_name(&self, x: i32, y: i32) -> Option<usize> {
        let row = self.hit_row(x, y)?;
        let name = self.row_rect(row, LVIR_LABEL);
        (x >= name.left && x < name.right).then_some(row)
    }

    fn set_state(&self, row: Option<usize>, state: u32, mask: u32) {
        let item = LVITEMW {
            state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state),
            stateMask: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(mask),
            ..Default::default()
        };
        // Index -1 applies the state to every item.
        let index = row.unwrap_or(usize::MAX);
        send(
            self.list,
            LVM_SETITEMSTATE,
            index,
            (&raw const item) as isize,
        );
    }

    fn redraw(&self, row: usize) {
        send(self.list, LVM_REDRAWITEMS, row, row as isize);
    }

    /// Brings the controls in line with the model after `change`.
    pub fn apply(&self, change: &ViewChange, panel: &Panel, separator: &str) {
        if change.is_empty() {
            return;
        }
        if change.location {
            if panel.is_opening() {
                self.wait();
            }
            self.set_branch(panel.branch().is_some());
            // A leading space keeps the text off the control's edge.
            let path = panel.location().map(|p| match panel.branch() {
                Some(listing) => format!(" {} \u{2014} {}", p.shown(), listing.title()),
                None => format!(" {}", p.shown()),
            });
            if self.cover.get().is_none() {
                self.set_title(&path.unwrap_or_default());
            }
        }
        let rows = panel.row_count();
        if change.layout {
            send(self.list, LVM_SETITEMCOUNT, rows, LVSICF_NOSCROLL as isize);
            self.set_state(None, 0, LVIS_SELECTED.0);
            for row in panel.marked_rows() {
                self.set_state(Some(row), LVIS_SELECTED.0, LVIS_SELECTED.0);
            }
            self.update_sort_arrows(panel);
        }
        for &row in &change.marks {
            let marked = matches!(panel.row(row), Some(Row::Entry { marked: true, .. }));
            self.set_state(
                Some(row),
                if marked { LVIS_SELECTED.0 } else { 0 },
                LVIS_SELECTED.0,
            );
            self.redraw(row);
        }
        if change.layout {
            // The vertical scroll bar may have just appeared or gone.
            self.fit_name_column();
            self.fit_to_content(panel, separator);
            self.widen_for_rights(panel);
        }
        if rows > 0 && (change.layout || change.cursor_from.is_some()) {
            let cursor = panel.cursor();
            self.set_state(Some(cursor), LVIS_FOCUSED.0, LVIS_FOCUSED.0);
            if change.cursor_from.is_some() || change.location {
                send(self.list, LVM_ENSUREVISIBLE, cursor, 0);
            }
            if let Some(previous) = change.cursor_from.filter(|&r| r < rows) {
                self.redraw(previous);
            }
            self.redraw(cursor);
        }
        if !panel.is_opening() {
            self.end_wait(panel);
        }
        if change.status || change.layout {
            let (totals, state) = (panel.totals(), panel.state());
            let status = match panel.branch() {
                Some(listing) => {
                    text::branch_status(&totals, state, listing, panel.scan(), separator)
                }
                None => text::status_line(&totals, state, separator),
            };
            let status = match panel.archive_note() {
                Some(note) => format!("{note} \u{2014} {status}"),
                None => status,
            };
            let status = match panel.archive_reading() {
                Some(percent) => format!("Reading the archive: {percent}% (Esc stops)"),
                None => status,
            };
            let line = match panel.filter() {
                Some(filter) if filter.is_typed() => {
                    format!(
                        " Filter \u{201C}{}\u{201D} \u{2014} {status}",
                        filter.text()
                    )
                }
                Some(filter) => format!(" {} \u{2014} {status}", filter.text()),
                None => format!(" {status}"),
            };
            // SAFETY: `self.status` is a live static control.
            let _ = unsafe { SetWindowTextW(self.status, &HSTRING::from(line)) };
        }
    }

    /// Leaves on the screen what the list shows, for a moment: a folder is
    /// often read at once, and its top would flash up before the list goes to
    /// the entry to come back to.
    fn wait(&self) {
        let most = tuning::numbers().folder_wait_ms as u32;
        if most == 0 {
            return;
        }
        if !self.waiting.replace(true) {
            send(self.list, WM_SETREDRAW, 0, 0);
        }
        // SAFETY: a timer of a live window of this thread.
        unsafe { SetTimer(Some(self.list), WAIT_TIMER, most, None) };
    }

    /// Shows the list as it is now.
    pub fn end_wait(&self, panel: &Panel) {
        if !self.waiting.replace(false) {
            return;
        }
        // SAFETY: ends the timer of a live window of this thread.
        let _ = unsafe { KillTimer(Some(self.list), WAIT_TIMER) };
        send(self.list, WM_SETREDRAW, 1, 0);
        // The scroll bar is there or gone only now.
        self.fit_name_column();
        if panel.row_count() > 0 {
            send(self.list, LVM_ENSUREVISIBLE, panel.cursor(), 0);
        }
        // SAFETY: repaints a live window with its frame.
        let _ = unsafe {
            RedrawWindow(
                Some(self.list),
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
            )
        };
    }

    /// Shows `cover` in place of the list and the status line, or these
    /// again. The caller lays out the panel, and applies it when they are
    /// back.
    pub fn set_cover(&self, cover: Option<HWND>) {
        self.cover.set(cover);
        let show = if cover.is_some() { SW_HIDE } else { SW_SHOW };
        for hwnd in [self.list, self.status] {
            // SAFETY: shows or hides live child windows.
            let _ = unsafe { ShowWindow(hwnd, show) };
        }
    }

    /// What stands in the path bar.
    pub fn set_title(&self, text: &str) {
        // SAFETY: `self.path` is a live static control.
        let _ = unsafe { SetWindowTextW(self.path, &HSTRING::from(text)) };
    }

    /// Shows a message in the status line until the next change.
    pub fn show_message(&self, text: &str) {
        // SAFETY: `self.status` is a live static control.
        let _ = unsafe { SetWindowTextW(self.status, &HSTRING::from(format!(" {text}"))) };
    }

    /// Repaints the cursor row after the active panel changed.
    pub fn redraw_cursor(&self, panel: &Panel) {
        if panel.row_count() > 0 {
            self.redraw(panel.cursor());
        }
    }

    fn update_sort_arrows(&self, panel: &Panel) {
        let header = HWND(send(self.list, LVM_GETHEADER, 0, 0).0 as *mut _);
        let sort = panel.sort();
        for (index, column) in COLUMNS.iter().enumerate().take(self.columns()) {
            let mut item = HDITEMW {
                mask: HDI_FORMAT,
                ..Default::default()
            };
            send(header, HDM_GETITEMW, index, (&raw mut item) as isize);
            let mut format = item.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
            if column.3 == Some(sort.key) {
                format |= if sort.descending {
                    HDF_SORTDOWN.0
                } else {
                    HDF_SORTUP.0
                };
            }
            item.fmt = HEADER_CONTROL_FORMAT_FLAGS(format);
            send(header, HDM_SETITEMW, index, (&raw const item) as isize);
        }
    }

    /// Shows icons from `image_list`. The app owns the list and shares it
    /// between both panels, hence `LVS_SHAREIMAGELISTS` at creation.
    /// `None`: no icons.
    pub fn set_image_list(&self, image_list: Option<HIMAGELIST>) {
        send(
            self.list,
            LVM_SETIMAGELIST,
            LVSIL_SMALL as usize,
            image_list.unwrap_or_default().0,
        );
        // Hidden entries get dimmed icons; the state comes from the model
        // through LVN_GETDISPINFO.
        send(self.list, LVM_SETCALLBACKMASK, LVIS_CUT.0 as usize, 0);
        // SAFETY: repaints a live list.
        let _ = unsafe { InvalidateRect(Some(self.list), None, false) };
    }

    /// Opens the inline prompt with `label` and `text` (selected), in place
    /// of the status line, and moves focus into it.
    pub fn show_prompt(&self, label: &str, text: &str) {
        // SAFETY: updates, shows and focuses live child windows.
        unsafe {
            let _ = SetWindowTextW(self.prompt_label, &HSTRING::from(format!(" {label}")));
            let _ = SetWindowTextW(self.prompt, &HSTRING::from(text));
            let _ = ShowWindow(self.status, SW_HIDE);
            let _ = ShowWindow(self.prompt_label, SW_SHOW);
            let _ = ShowWindow(self.prompt, SW_SHOW);
            let _ = SetFocus(Some(self.prompt));
        }
        send(self.prompt, EM_SETSEL, 0, -1);
    }

    /// Selects the first `length` UTF-16 units of the prompt's text.
    pub fn select_prompt(&self, length: usize) {
        send(self.prompt, EM_SETSEL, 0, length as isize);
    }

    /// Moves the open prompt over the name in `row`, in the list's font, and
    /// shows the status line again.
    pub fn prompt_over_name(&self, row: usize) {
        let name = self.row_rect(row, LVIR_LABEL);
        // The name with its extension: as wide as both columns.
        let columns = [0, 1].map(|c| send(self.list, LVM_GETCOLUMNWIDTH, c, 0).0 as i32);
        let mut client = RECT::default();
        let mut corners = [
            POINT {
                x: name.left - 2,
                y: name.top - 3,
            },
            POINT {
                x: columns[0] + columns[1],
                y: name.bottom + 3,
            },
        ];
        let mut home = RECT::default();
        // SAFETY: reads, moves and shows live windows of this thread; the
        // points and rectangles are valid for the calls.
        unsafe {
            let _ = GetClientRect(self.list, &mut client);
            corners[1].x = corners[1].x.min(client.right);
            let parent = GetParent(self.list).unwrap_or_default();
            MapWindowPoints(Some(self.list), Some(parent), &mut corners);
            let _ = GetWindowRect(self.prompt, &mut home);
            let mut ends = [
                POINT {
                    x: home.left,
                    y: home.top,
                },
                POINT {
                    x: home.right,
                    y: home.bottom,
                },
            ];
            MapWindowPoints(None, Some(parent), &mut ends);
            self.prompt_home.set(Some(RECT {
                left: ends[0].x,
                top: ends[0].y,
                right: ends[1].x,
                bottom: ends[1].y,
            }));
            let _ = ShowWindow(self.prompt_label, SW_HIDE);
            let _ = ShowWindow(self.status, SW_SHOW);
            let _ = SetWindowPos(
                self.prompt,
                Some(HWND_TOP),
                corners[0].x,
                corners[0].y,
                corners[1].x - corners[0].x,
                corners[1].y - corners[0].y,
                SWP_NOACTIVATE,
            );
        }
        let font = send(self.list, WM_GETFONT, 0, 0).0 as usize;
        send(self.prompt, WM_SETFONT, font, 1);
    }

    pub fn prompt_is_over_name(&self) -> bool {
        self.prompt_home.get().is_some()
    }

    /// Closes the prompt and shows the status line again. Focus is the
    /// caller's to move.
    pub fn hide_prompt(&self) {
        // SAFETY: hides and shows live child windows.
        unsafe {
            let _ = ShowWindow(self.prompt, SW_HIDE);
            let _ = ShowWindow(self.prompt_label, SW_HIDE);
            let _ = ShowWindow(self.status, SW_SHOW);
        }
        if let Some(home) = self.prompt_home.take() {
            move_to(self.prompt, &home);
            let font = send(self.status, WM_GETFONT, 0, 0).0 as usize;
            send(self.prompt, WM_SETFONT, font, 1);
        }
    }

    /// The text typed into the prompt.
    pub fn prompt_text(&self) -> String {
        window_text(self.prompt)
    }

    /// Replaces the path bar with an edit holding `text`, selected.
    pub fn show_path_edit(&self, text: &str) {
        // SAFETY: updates, shows and focuses live child windows.
        unsafe {
            let _ = SetWindowTextW(self.path_edit, &HSTRING::from(text));
            let _ = ShowWindow(self.path, SW_HIDE);
            let _ = ShowWindow(self.path_edit, SW_SHOW);
            let _ = SetFocus(Some(self.path_edit));
        }
        send(self.path_edit, EM_SETSEL, 0, -1);
    }

    pub fn hide_path_edit(&self) {
        // SAFETY: hides and shows live child windows.
        unsafe {
            let _ = ShowWindow(self.path_edit, SW_HIDE);
            let _ = ShowWindow(self.path, SW_SHOW);
        }
    }

    pub fn path_text(&self) -> String {
        window_text(self.path_edit)
    }

    /// Repaints the rows after new icons arrived.
    pub fn repaint_rows(&self) {
        // SAFETY: repaints a live list; double buffering avoids flicker.
        let _ = unsafe { InvalidateRect(Some(self.list), None, false) };
    }

    /// Answers `LVN_GETDISPINFOW` from the in-memory snapshot. `icon` is the
    /// row's image list index when the list asks for one and icons are on.
    ///
    /// # Safety
    /// `info` must be the notification structure the list just sent.
    pub unsafe fn fill_display_info(
        &self,
        info: &mut NMLVDISPINFOW,
        panel: &Panel,
        separator: &str,
        icon: Option<i32>,
    ) {
        let item = &mut info.item;
        if (item.mask & LVIF_IMAGE).0 != 0 {
            item.iImage = icon.unwrap_or(I_IMAGENONE);
        }
        if (item.mask & LVIF_STATE).0 != 0 {
            let hidden = usize::try_from(item.iItem).ok().is_some_and(|row| {
                matches!(panel.row(row), Some(Row::Entry { entry, .. }) if entry.attributes().hidden)
            });
            if hidden {
                item.state = LIST_VIEW_ITEM_STATE_FLAGS(item.state.0 | LVIS_CUT.0);
            }
            item.stateMask = LIST_VIEW_ITEM_STATE_FLAGS(item.stateMask.0 | LVIS_CUT.0);
        }
        if (item.mask & LVIF_TEXT).0 == 0 || item.pszText.is_null() || item.cchTextMax <= 0 {
            return;
        }
        let Ok(row) = usize::try_from(item.iItem) else {
            return;
        };
        let text = cell_text(panel, row, item.iSubItem, separator, self.names.get());
        let capacity = item.cchTextMax as usize - 1;
        let mut written = 0;
        for (i, unit) in text.encode_utf16().take(capacity).enumerate() {
            // SAFETY: the list provides a buffer of `cchTextMax` units.
            unsafe { *item.pszText.0.add(i) = unit };
            written = i + 1;
        }
        // SAFETY: `written <= capacity < cchTextMax`.
        unsafe { *item.pszText.0.add(written) = 0 };
    }

    fn row_rect(&self, row: usize, part: u32) -> RECT {
        let mut rect = RECT {
            left: part as i32,
            ..Default::default()
        };
        send(self.list, LVM_GETITEMRECT, row, (&raw mut rect) as isize);
        rect
    }

    /// The list fills the cursor bar only behind the text: this puts it under
    /// the icon too, which keeps its color.
    fn draw_cursor_icon(&self, hdc: HDC, row: usize, bar: HBRUSH) {
        let list = HIMAGELIST(send(self.list, LVM_GETIMAGELIST, LVSIL_SMALL as usize, 0).0);
        let mut item = LVITEMW {
            mask: LVIF_IMAGE | LVIF_STATE,
            stateMask: LVIS_CUT,
            iItem: row as i32,
            ..Default::default()
        };
        let known = send(self.list, LVM_GETITEMW, 0, (&raw mut item) as isize).0 != 0;
        // The arrow to the parent folder is black like the text beside it.
        if item.iImage == glyphs::image_index(IconKind::Parent, false) {
            item.iImage = glyphs::PARENT_AT_CURSOR;
        }
        let icon = self.row_rect(row, LVIR_ICON);
        let ground = RECT {
            right: self.row_rect(row, LVIR_LABEL).left,
            ..self.row_rect(row, LVIR_BOUNDS)
        };
        // SAFETY: `hdc` belongs to the list during this notification; the
        // brush outlives the paint.
        unsafe { FillRect(hdc, &ground, bar) };
        if list.is_invalid() || !known || item.iImage < 0 {
            return;
        }
        // Hidden files stay dimmed.
        let style = if item.state.0 & LVIS_CUT.0 != 0 {
            ILD_TRANSPARENT | ILD_BLEND50
        } else {
            ILD_TRANSPARENT
        };
        let (mut width, mut height) = (0, 0);
        // SAFETY: `hdc` belongs to the list during this notification; the
        // image list outlives the paint.
        unsafe {
            let _ = ImageList_GetIconSize(list, Some(&raw mut width), Some(&raw mut height));
            let y = icon.top + (icon.bottom - icon.top - height) / 2;
            let none = COLORREF(CLR_NONE as u32);
            let _ = ImageList_DrawEx(
                list,
                item.iImage,
                hdc,
                icon.left,
                y,
                0,
                0,
                none,
                none,
                style,
            );
        }
    }

    /// The dark theme of Windows draws lines between the columns: takes away
    /// the one between names and extensions that are shown together. They
    /// come after everything else, so call this when the list has painted.
    pub fn erase_extension_line(&self, panel: &Panel, active: bool, theme: &Theme) {
        if !self.joins_extension() || !theme.palette.is_dark() {
            return;
        }
        let mut area = RECT::default();
        // SAFETY: measures a live list.
        if unsafe { GetClientRect(self.list, &mut area) }.is_err() {
            return;
        }
        let end = send(self.list, LVM_GETCOLUMNWIDTH, 0, 0).0 as i32;
        // SAFETY: reads the DPI of a live window. The line keeps a distance
        // from the edge that grows with it.
        let dpi = unsafe { GetDpiForWindow(self.list) }.max(96) as i32;
        let line = RECT {
            left: end - 3 * dpi / 96,
            right: end + 1,
            ..area
        };
        let cursor = self.row_rect(panel.cursor(), LVIR_BOUNDS);
        let (bar, ground) = (theme.brushes[0], theme.brushes[3]);
        // SAFETY: paints a live list with its own DC, released at the end; the
        // brushes outlive the paint.
        unsafe {
            let hdc = GetDC(Some(self.list));
            FillRect(hdc, &line, ground);
            if cursor.bottom > cursor.top {
                let row = RECT {
                    top: cursor.top,
                    bottom: cursor.bottom,
                    ..line
                };
                FillRect(hdc, &row, bar);
                if !active {
                    // Only its frame, two pixels thick.
                    let inside = RECT {
                        top: row.top + 2,
                        bottom: row.bottom - 2,
                        ..row
                    };
                    FillRect(hdc, &inside, ground);
                }
            }
            ReleaseDC(Some(self.list), hdc);
        }
    }

    /// Handles `NM_CUSTOMDRAW` for the list.
    pub fn custom_draw(
        &self,
        draw: &mut NMLVCUSTOMDRAW,
        panel: &Panel,
        active: bool,
        theme: &Theme,
    ) -> LRESULT {
        let stage = draw.nmcd.dwDrawStage;
        if stage == CDDS_PREPAINT {
            return LRESULT(CDRF_NOTIFYITEMDRAW as isize);
        }
        let row = draw.nmcd.dwItemSpec;
        let is_cursor = row == panel.cursor();
        if stage == CDDS_ITEMPREPAINT {
            let (folder, marked, dim) = match panel.row(row) {
                Some(Row::Entry { entry, marked }) => {
                    let attributes = entry.attributes();
                    let dim = attributes.hidden || attributes.system;
                    (entry.is_dir(), marked, dim)
                }
                _ => (true, false, false),
            };
            // The model, not the native selection, decides how rows look.
            draw.nmcd.uItemState &= !(CDIS_SELECTED | CDIS_FOCUS);
            if is_cursor && active {
                draw.clrText = if marked {
                    theme.palette.cursor_mark
                } else {
                    theme.palette.cursor_text
                };
                draw.clrTextBk = theme.palette.cursor;
            } else {
                draw.clrText = match panel.row(row) {
                    Some(Row::Entry { entry, .. }) => theme.text_color(entry, marked, dim),
                    _ => theme.palette.text,
                };
                draw.clrTextBk = theme.palette.window;
            }
            let font = theme.row_font(folder, marked);
            // SAFETY: the list owns `hdc` for the duration of this notification.
            unsafe { SelectObject(draw.nmcd.hdc, font.into()) };
            let mut result = CDRF_NEWFONT;
            if is_cursor {
                result |= CDRF_NOTIFYPOSTPAINT;
            }
            return LRESULT(result as isize);
        }
        if stage == CDDS_ITEMPOSTPAINT && is_cursor && active {
            self.draw_cursor_icon(draw.nmcd.hdc, row, theme.brushes[0]);
        }
        if stage == CDDS_ITEMPOSTPAINT && is_cursor && !active {
            let mut bounds = self.row_rect(row, LVIR_BOUNDS);
            // SAFETY: `hdc` belongs to the list during this notification;
            // the brush is owned by the theme, which outlives the paint.
            unsafe {
                let brush = theme.brushes[0];
                FrameRect(draw.nmcd.hdc, &bounds, brush);
                let _ = InflateRect(&mut bounds, -1, -1);
                FrameRect(draw.nmcd.hdc, &bounds, brush);
            }
        }
        LRESULT(CDRF_DODEFAULT as isize)
    }
}

fn move_to(hwnd: HWND, to: &RECT) {
    // SAFETY: moves a live child window of this thread.
    let _ = unsafe {
        MoveWindow(
            hwnd,
            to.left,
            to.top,
            to.right - to.left,
            to.bottom - to.top,
            true,
        )
    };
}

fn insert_column(list: HWND, index: usize, width: i32) {
    let (title, _, right, _) = COLUMNS[index];
    let mut title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let column = LVCOLUMNW {
        mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
        fmt: if right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
        cx: width,
        pszText: PWSTR(title.as_mut_ptr()),
        iSubItem: index as i32,
        ..Default::default()
    };
    send(list, LVM_INSERTCOLUMNW, index, (&raw const column) as isize);
}

fn cell_text(panel: &Panel, row: usize, column: i32, separator: &str, look: NameLook) -> String {
    let NameLook { full, brackets } = look;
    match panel.row(row) {
        None => String::new(),
        Some(Row::Parent) => match column {
            0 if brackets => "[..]".to_owned(),
            0 => "..".to_owned(),
            2 => "<DIR>".to_owned(),
            _ => String::new(),
        },
        Some(Row::Entry { entry, .. }) => match column {
            0 if brackets && entry.is_dir() => format!("[{}]", entry.name().to_string_lossy()),
            0 if full => entry.name().to_string_lossy().into_owned(),
            0 => entry.display_parts().0,
            1 if full => String::new(),
            1 => entry.display_parts().1,
            2 if entry.is_counting() => "?".to_owned(),
            2 if entry.has_size() => text::group_digits(entry.size(), separator),
            2 if entry.is_dir() && entry.attributes().reparse_point => "<LINK>".to_owned(),
            2 => "<DIR>".to_owned(),
            3 => entry
                .modified()
                .map(crate::ui::format::date_time)
                .unwrap_or_default(),
            4 => entry.attributes_text(),
            5 if panel.location().is_some_and(device::is_server) => {
                device::shown_below(&entry.folder())
            }
            5 => entry.folder().into_owned(),
            _ => String::new(),
        },
    }
}

/// How wide a line is in the font of a control.
fn text_width(control: HWND, text: &str) -> i32 {
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut size = windows::Win32::Foundation::SIZE::default();
    // SAFETY: measures in the control's own DC, which gets its font back.
    unsafe {
        let hdc = GetDC(Some(control));
        let font = HFONT(send(control, WM_GETFONT, 0, 0).0 as *mut _);
        let before = SelectObject(hdc, font.into());
        let _ = GetTextExtentPoint32W(hdc, &text, &mut size);
        SelectObject(hdc, before);
        ReleaseDC(Some(control), hdc);
    }
    size.cx
}

pub fn window_text(hwnd: HWND) -> String {
    // SAFETY: reads the text of a live window into a sized buffer.
    unsafe {
        let length = GetWindowTextLengthW(hwnd).max(0) as usize;
        let mut buffer = vec![0u16; length + 1];
        let copied = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
        String::from_utf16_lossy(&buffer[..copied])
    }
}
